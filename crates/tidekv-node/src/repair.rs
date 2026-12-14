//! Anti-entropy repair: find and fix differences between replicas in the background.
//!
//! To compare a range without sending all of it, each side splits the range into 1,024
//! buckets (leaves) and computes a fingerprint per bucket: the XOR of a hash of every record
//! (key, timestamp, tombstone flag) in it. XOR does not depend on order, so one sequential scan
//! is enough. A Merkle tree built on the leaves gives a single root hash: equal roots mean the
//! replicas match and nothing else is sent. Otherwise only the buckets whose fingerprints
//! differ are exchanged, and each side keeps the newest version of every key.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tidekv_types::api::{CleanupReport, RepairReport};
use tidekv_types::{Record, TokenRange};
use uuid::Uuid;
use xxhash_rust::xxh3::xxh3_64;

use crate::error::RequestError;
use crate::node::Node;
use crate::protocol::{FETCH, FetchReply, FetchRequest, MERKLE, MerkleReply, MerkleRequest};

/// Buckets per range.
pub const LEAVES: u32 = 1024;
/// Buckets fetched per request, so a full-range transfer is split into several messages.
const BUCKETS_PER_FETCH: usize = 128;
/// Records per write message when pushing repairs.
const PUSH_BATCH: usize = 500;

/// Fingerprints of a range: one per leaf, plus the Merkle root over them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    pub root: u64,
    pub leaves: Vec<u64>,
}

fn digest(r: &Record) -> u64 {
    let mut buf = Vec::with_capacity(r.key.len() + 17);
    buf.extend_from_slice(&r.key);
    buf.extend_from_slice(&r.ts.to_bytes());
    buf.push(r.is_tombstone() as u8);
    xxh3_64(&buf)
}

pub fn fingerprint(records: &[Record], range: TokenRange, leaves: u32) -> Fingerprint {
    let mut l = vec![0u64; leaves as usize];
    for r in records {
        l[range.bucket(tidekv_storage::token(&r.key), leaves) as usize] ^= digest(r);
    }
    Fingerprint {
        root: merkle_root(&l),
        leaves: l,
    }
}

/// Hashes pairs of nodes level by level until one hash is left.
pub fn merkle_root(leaves: &[u64]) -> u64 {
    let mut level = leaves.to_vec();
    while level.len() > 1 {
        level = level
            .chunks(2)
            .map(|pair| {
                let mut buf = [0u8; 16];
                buf[..8].copy_from_slice(&pair[0].to_le_bytes());
                buf[8..].copy_from_slice(&pair.get(1).copied().unwrap_or(0).to_le_bytes());
                xxh3_64(&buf)
            })
            .collect();
    }
    level.first().copied().unwrap_or(0)
}

/// Outcome of repairing one range with one peer.
#[derive(Debug, Clone, Copy, Default)]
pub struct RangeOutcome {
    pub in_sync: bool,
    pub pulled: usize,
    pub pushed: usize,
}

impl Node {
    pub async fn local_scan(&self, range: TokenRange) -> Result<Vec<Record>, RequestError> {
        let storage = self.storage.clone();
        tokio::task::spawn_blocking(move || storage.scan_range(range))
            .await
            .map_err(|e| RequestError::Internal(e.to_string()))?
            .map_err(RequestError::from)
    }

    pub async fn handle_merkle(&self, req: MerkleRequest) -> Result<MerkleReply, String> {
        let records = self
            .local_scan(req.range)
            .await
            .map_err(|e| e.to_string())?;
        let fp = fingerprint(&records, req.range, req.leaves);
        Ok(if fp.root == req.root {
            MerkleReply::InSync
        } else {
            MerkleReply::Leaves(fp.leaves)
        })
    }

    pub async fn handle_fetch(&self, req: FetchRequest) -> Result<FetchReply, String> {
        let records = self
            .local_scan(req.range)
            .await
            .map_err(|e| e.to_string())?;
        let records = if req.buckets.is_empty() {
            records
        } else {
            let wanted: std::collections::HashSet<u32> = req.buckets.into_iter().collect();
            records
                .into_iter()
                .filter(|r| {
                    wanted.contains(&req.range.bucket(tidekv_storage::token(&r.key), req.leaves))
                })
                .collect()
        };
        Ok(FetchReply { records })
    }

    /// Compares one range with one peer and copies whatever is missing or older on either side.
    pub async fn repair_range(
        &self,
        range: TokenRange,
        peer: Uuid,
    ) -> Result<RangeOutcome, RequestError> {
        let addr = self
            .membership
            .peer_addr(peer)
            .ok_or_else(|| RequestError::Internal(format!("unknown node {peer}")))?;
        let timeout = self.config.request_timeout().max(Duration::from_secs(5));
        let local = self.local_scan(range).await?;
        let mine = fingerprint(&local, range, LEAVES);
        let reply: MerkleReply = self
            .transport
            .call(
                &addr,
                MERKLE,
                &MerkleRequest {
                    range,
                    leaves: LEAVES,
                    root: mine.root,
                },
                timeout,
            )
            .await
            .map_err(|e| RequestError::Unavailable(e.to_string()))?;
        let theirs = match reply {
            MerkleReply::InSync => {
                return Ok(RangeOutcome {
                    in_sync: true,
                    ..Default::default()
                });
            }
            MerkleReply::Leaves(l) => l,
        };
        let differing: Vec<u32> = (0..LEAVES)
            .filter(|&i| theirs.get(i as usize) != Some(&mine.leaves[i as usize]))
            .collect();
        let mut remote: HashMap<Vec<u8>, Record> = HashMap::new();
        for chunk in differing.chunks(BUCKETS_PER_FETCH) {
            let req = FetchRequest {
                range,
                leaves: LEAVES,
                buckets: chunk.to_vec(),
            };
            let reply: FetchReply = self
                .transport
                .call(&addr, FETCH, &req, timeout)
                .await
                .map_err(|e| RequestError::Unavailable(e.to_string()))?;
            remote.extend(reply.records.into_iter().map(|r| (r.key.clone(), r)));
        }
        let wanted: std::collections::HashSet<u32> = differing.iter().copied().collect();
        let local: HashMap<Vec<u8>, Record> = local
            .into_iter()
            .filter(|r| wanted.contains(&range.bucket(tidekv_storage::token(&r.key), LEAVES)))
            .map(|r| (r.key.clone(), r))
            .collect();
        // Pull what we lack or hold an older version of; push what the peer lacks or holds older.
        let pull: Vec<Record> = remote
            .values()
            .filter(|theirs| {
                local
                    .get(&theirs.key)
                    .is_none_or(|ours| ours.ts < theirs.ts)
            })
            .cloned()
            .collect();
        // Never push a key to a node that does not replicate it: a source that only held a
        // range before a membership change (and may have cleaned it up since) must not get it back.
        let (current, future) = (
            self.membership.current_ring(),
            self.membership.future_ring(),
        );
        let owns = |r: &Record| {
            let t = tidekv_storage::token(&r.key);
            current.is_replica(peer, t) || future.is_replica(peer, t)
        };
        let push: Vec<Record> = local
            .values()
            .filter(|ours| {
                remote
                    .get(&ours.key)
                    .is_none_or(|theirs| theirs.ts < ours.ts)
            })
            .filter(|ours| owns(ours))
            .cloned()
            .collect();
        for r in &pull {
            if self.hlc.observe(r.ts).is_some() {
                self.metrics.clock_drift_warnings.inc();
            }
        }
        let (pulled, pushed) = (pull.len(), push.len());
        if !pull.is_empty() {
            self.local_put(pull).await?;
        }
        for batch in push.chunks(PUSH_BATCH) {
            self.replicate_to(peer, batch.to_vec(), timeout).await?;
        }
        Ok(RangeOutcome {
            in_sync: false,
            pulled,
            pushed,
        })
    }

    /// Repairs a list of ranges, each with the given peers. Peers that are down count as errors.
    async fn repair_ranges(&self, work: Vec<(TokenRange, Vec<Uuid>)>) -> RepairReport {
        let mut report = RepairReport::default();
        let pause = Duration::from_millis(self.config.repair_pause_ms);
        for (range, peers) in work {
            for peer in peers.into_iter().filter(|p| *p != self.id) {
                if !self.membership.is_alive(peer) {
                    report.errors += 1;
                    continue;
                }
                report.ranges_compared += 1;
                self.metrics.repair_ranges_compared.inc();
                match self.repair_range(range, peer).await {
                    Ok(o) => {
                        report.ranges_in_sync += o.in_sync as usize;
                        report.records_transferred += o.pulled + o.pushed;
                        self.metrics
                            .repair_records_transferred
                            .add((o.pulled + o.pushed) as u64);
                    }
                    Err(e) => {
                        report.errors += 1;
                        tracing::debug!(%range, peer = %Node::short_id(peer), error = %e, "repair of a range failed");
                    }
                }
            }
            if !pause.is_zero() {
                tokio::time::sleep(pause).await;
            }
        }
        report
    }

    /// Repairs every range this node replicates (`primary_only`: only ranges where it is the
    /// first replica, which is what the periodic job does so each range is repaired once).
    pub async fn repair(&self, primary_only: bool) -> RepairReport {
        let _guard = self.repair_lock.lock().await;
        let ring = self.membership.current_ring();
        let work = if primary_only {
            ring.primary_ranges_of(self.id)
        } else {
            ring.ranges_of(self.id)
        };
        let started = std::time::Instant::now();
        let report = self.repair_ranges(work).await;
        tracing::info!(
            ranges_compared = report.ranges_compared,
            in_sync = report.ranges_in_sync,
            records_transferred = report.records_transferred,
            errors = report.errors,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "repair finished"
        );
        report
    }

    /// Pulls (and pushes) the data of ranges this node just gained.
    pub(crate) async fn repair_gained(&self, arcs: Vec<(TokenRange, Vec<Uuid>)>) -> RepairReport {
        let _guard = self.repair_lock.lock().await;
        let report = self.repair_ranges(arcs).await;
        tracing::info!(
            ranges_compared = report.ranges_compared,
            records_transferred = report.records_transferred,
            errors = report.errors,
            "repaired ranges gained after a membership change"
        );
        report
    }

    pub(crate) fn start_repair_loop(self: &Arc<Self>) {
        if self.config.repair_interval_secs == 0 {
            return;
        }
        self.spawn_loop("repair", |node| async move {
            let every = Duration::from_secs(node.config.repair_interval_secs);
            loop {
                tokio::time::sleep(every).await;
                node.repair(true).await;
            }
        });
    }

    /// Deletes local data for keys this node no longer replicates (after a membership change).
    pub async fn cleanup(&self) -> Result<CleanupReport, RequestError> {
        let _guard = self.repair_lock.lock().await;
        let (current, future, me) = (
            self.membership.current_ring(),
            self.membership.future_ring(),
            self.id,
        );
        let storage = self.storage.clone();
        let stats = tokio::task::spawn_blocking(move || {
            storage.compact_with_filter(&|t| current.is_replica(me, t) || future.is_replica(me, t))
        })
        .await
        .map_err(|e| RequestError::Internal(e.to_string()))??;
        tracing::info!(records_removed = stats.filtered, "cleanup finished");
        Ok(CleanupReport {
            records_removed: stats.filtered,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tidekv_types::Timestamp;

    fn records(n: usize) -> Vec<Record> {
        (0..n)
            .map(|i| Record::put(format!("key-{i}"), "v", Timestamp::new(i as u64, 0, 1)))
            .collect()
    }

    #[test]
    fn identical_data_gives_identical_fingerprints_in_any_order() {
        let a = records(5_000);
        let mut b = a.clone();
        b.reverse();
        assert_eq!(
            fingerprint(&a, TokenRange::FULL, LEAVES),
            fingerprint(&b, TokenRange::FULL, LEAVES)
        );
    }

    #[test]
    fn one_changed_key_changes_exactly_one_leaf_and_the_root() {
        let a = records(5_000);
        let mut b = a.clone();
        b[1234].ts = Timestamp::new(999_999, 0, 1);
        let (fa, fb) = (
            fingerprint(&a, TokenRange::FULL, LEAVES),
            fingerprint(&b, TokenRange::FULL, LEAVES),
        );
        assert_ne!(fa.root, fb.root);
        assert_eq!(
            fa.leaves
                .iter()
                .zip(&fb.leaves)
                .filter(|(x, y)| x != y)
                .count(),
            1
        );
        let mut c = a.clone();
        c[10].value = None;
        assert_ne!(
            fingerprint(&c, TokenRange::FULL, LEAVES).root,
            fa.root,
            "a tombstone differs from a value"
        );
    }

    #[test]
    fn records_land_in_buckets_inside_a_wrapping_range() {
        let range = TokenRange::new(u64::MAX - u64::MAX / 3, u64::MAX / 3);
        let recs: Vec<Record> = records(3_000)
            .into_iter()
            .filter(|r| range.contains(tidekv_storage::token(&r.key)))
            .collect();
        let fp = fingerprint(&recs, range, 16);
        assert!(fp.leaves.iter().filter(|l| **l != 0).count() > 12);
    }
}
