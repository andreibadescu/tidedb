//! Paged scans: every key of the cluster, one page at a time, in token order.
//!
//! Every key has a token (a 64-bit hash of the key), and every node stores its records sorted
//! by token, then key. A scan walks the token space from 0 to the largest token. The ring
//! divides that space into intervals, each with its own replicas; for each interval the
//! coordinator asks as many replicas as the consistency level needs for a page of records,
//! keeps the newest version of every key, and leaves deleted keys out.
//!
//! The position reached so far is a [`Cursor`]: a token, and optionally the last key returned
//! at that token. It names no node or range, so it stays valid when nodes join or leave
//! between pages. Pages only move forward, so a key is returned at most once in a whole scan.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::sync::Arc;
use std::time::Duration;

use tidedb_types::api::MAX_SCAN_LIMIT;
use tidedb_types::{Consistency, MAX_KEY_LEN, Record};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::error::RequestError;
use crate::node::Node;
use crate::protocol::{ReplicaScan, SCAN, ScanReply};
use crate::ring::Ring;

/// The most a replica returns for one request, and about the most one page holds, in bytes
/// of keys and values.
pub const MAX_SCAN_BYTES: usize = 4 * 1024 * 1024;

/// A page ends after this many intervals even if it holds fewer records than asked for, so a
/// page over an almost empty cluster still answers quickly.
pub const MAX_INTERVALS_PER_PAGE: usize = 64;

/// A position in token space: "every key with token >= `token`", or, with `after`, "the keys
/// after `after` at `token`, then larger tokens".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    pub token: u64,
    pub after: Option<Vec<u8>>,
}

impl Cursor {
    /// The start of the ring.
    pub const START: Cursor = Cursor {
        token: 0,
        after: None,
    };

    /// The position just after the record with this key.
    pub fn after_key(key: &[u8]) -> Cursor {
        Cursor {
            token: tidedb_storage::token(key),
            after: Some(key.to_vec()),
        }
    }

    /// Parses `TTTTTTTTTTTTTTTT` or `TTTTTTTTTTTTTTTT.KKKK...`: 16 lowercase hex digits of
    /// token, then optionally a dot and the key's bytes in lowercase hex (1 to 1,024 bytes).
    pub fn parse(s: &str) -> Result<Cursor, String> {
        let invalid = || {
            "invalid cursor: expected 16 lowercase hex digits (the token), optionally followed by \
             a dot and the key in lowercase hex, as returned in \"next\""
                .to_string()
        };
        let hex = |s: &str| s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        let (token, key) = match s.split_once('.') {
            Some((token, key)) => (token, Some(key)),
            None => (s, None),
        };
        if token.len() != 16 || !hex(token) {
            return Err(invalid());
        }
        let token = u64::from_str_radix(token, 16).map_err(|_| invalid())?;
        let after = match key {
            None => None,
            Some(key) => {
                if key.is_empty() || key.len() % 2 != 0 || key.len() > 2 * MAX_KEY_LEN || !hex(key)
                {
                    return Err(invalid());
                }
                let bytes = (0..key.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&key[i..i + 2], 16))
                    .collect::<Result<Vec<u8>, _>>()
                    .map_err(|_| invalid())?;
                Some(bytes)
            }
        };
        Ok(Cursor { token, after })
    }
}

impl std::fmt::Display for Cursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:016x}", self.token)?;
        if let Some(key) = &self.after {
            f.write_str(".")?;
            for b in key {
                write!(f, "{b:02x}")?;
            }
        }
        Ok(())
    }
}

/// One page of a scan: the live records (deleted keys left out) and where the next page
/// starts, `None` at the end of the ring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanPage {
    pub records: Vec<Record>,
    pub next: Option<Cursor>,
}

/// The replicas' answers for one interval, merged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Merged {
    /// The newest version of each key, tombstones included, in `(token, key)` order.
    pub records: Vec<Record>,
    /// True if the records cover the whole interval; otherwise they cover it only up to the
    /// last one.
    pub complete: bool,
    /// Bytes of keys and values in `records`.
    pub bytes: usize,
}

fn position(r: &Record) -> (u64, Vec<u8>) {
    (tidedb_storage::token(&r.key), r.key.clone())
}

fn size(r: &Record) -> usize {
    r.key.len() + r.value.as_ref().map_or(0, Vec::len)
}

/// Merges the replicas' answers for one interval: the newest version of each key, at most
/// `limit` records, stopping once they hold `max_bytes`.
///
/// A replica that answered "more follows" has only covered the interval up to its last
/// record, so the merged answer is complete only up to the smallest such last record:
/// everything after it is dropped (it comes again in the next page). Without that rule a key
/// held only by a replica whose answer was cut short could be skipped for good.
pub(crate) fn merge_answers(answers: Vec<ScanReply>, limit: usize, max_bytes: usize) -> Merged {
    let mut cut: Option<(u64, Vec<u8>)> = None;
    let mut newest: BTreeMap<(u64, Vec<u8>), Record> = BTreeMap::new();
    for answer in answers {
        if answer.more
            && let Some(last) = answer.records.last()
        {
            let last = position(last);
            if cut.as_ref().is_none_or(|c| last < *c) {
                cut = Some(last);
            }
        }
        for r in answer.records {
            match newest.entry(position(&r)) {
                Entry::Vacant(e) => {
                    e.insert(r);
                }
                Entry::Occupied(mut e) => {
                    if r.ts > e.get().ts {
                        e.insert(r);
                    }
                }
            }
        }
    }
    let mut out = Merged {
        records: Vec::new(),
        complete: cut.is_none(),
        bytes: 0,
    };
    for (pos, r) in newest {
        if cut.as_ref().is_some_and(|c| pos > *c) {
            break;
        }
        if out.records.len() >= limit || out.bytes >= max_bytes {
            out.complete = false;
            break;
        }
        out.bytes += size(&r);
        out.records.push(r);
    }
    out
}

/// The ring as non-wrapping intervals `[lo, hi]` with their replicas, in token order. They
/// cover every token exactly once.
pub(crate) fn intervals(ring: &Ring) -> Vec<(u64, u64, Vec<Uuid>)> {
    let mut out: Vec<(u64, u64, Vec<Uuid>)> = ring
        .ranges()
        .into_iter()
        .flat_map(|(range, replicas)| {
            range
                .linear_parts()
                .into_iter()
                .map(move |(lo, hi)| (lo, hi, replicas.clone()))
        })
        .collect();
    out.sort_by_key(|(lo, _, _)| *lo);
    out
}

impl Node {
    /// Replica side of a scan: one page of an interval from local storage.
    pub async fn handle_replica_scan(&self, req: ReplicaScan) -> Result<ScanReply, String> {
        if req.lo > req.hi {
            return Err(format!("empty interval [{}, {}]", req.lo, req.hi));
        }
        if req.limit == 0 || req.limit as usize > MAX_SCAN_LIMIT {
            return Err(format!(
                "a scan limit is 1 to {MAX_SCAN_LIMIT} records, not {}",
                req.limit
            ));
        }
        if req.max_bytes == 0 || req.max_bytes as usize > MAX_SCAN_BYTES {
            return Err(format!(
                "a scan answer is 1 to {MAX_SCAN_BYTES} bytes, not {}",
                req.max_bytes
            ));
        }
        self.local_scan_page(req).await.map_err(|e| e.to_string())
    }

    async fn local_scan_page(&self, req: ReplicaScan) -> Result<ScanReply, RequestError> {
        let storage = self.storage.clone();
        let page = tokio::task::spawn_blocking(move || {
            storage.scan_page(
                req.lo,
                req.hi,
                req.after.as_deref(),
                req.limit as usize,
                req.max_bytes as usize,
            )
        })
        .await
        .map_err(|e| RequestError::Internal(e.to_string()))??;
        Ok(ScanReply {
            records: page.records,
            more: page.more,
        })
    }

    async fn scan_from(
        &self,
        target: Uuid,
        req: ReplicaScan,
        timeout: Duration,
    ) -> Result<ScanReply, RequestError> {
        let result = self.scan_from_inner(target, req, timeout).await;
        self.metrics
            .replica_requests
            .inc(&["scan", if result.is_ok() { "ok" } else { "error" }]);
        result
    }

    async fn scan_from_inner(
        &self,
        target: Uuid,
        req: ReplicaScan,
        timeout: Duration,
    ) -> Result<ScanReply, RequestError> {
        let reply = if target == self.id {
            self.local_scan_page(req).await?
        } else {
            let addr = self
                .membership
                .peer_addr(target)
                .ok_or_else(|| RequestError::Internal(format!("unknown node {target}")))?;
            self.transport
                .call::<_, ScanReply>(&addr, SCAN, &req, timeout)
                .await
                .map_err(|e| RequestError::Unavailable(e.to_string()))?
        };
        if reply.more && reply.records.is_empty() {
            return Err(RequestError::Internal(format!(
                "node {target} answered an empty scan page with more to follow"
            )));
        }
        Ok(reply)
    }

    /// Asks the live replicas of one interval for a page, the way a read does, and returns
    /// as many answers as the consistency level needs.
    async fn scan_replicas(
        self: &Arc<Self>,
        replicas: &[Uuid],
        req: ReplicaScan,
        cl: Consistency,
    ) -> Result<Vec<ScanReply>, RequestError> {
        let what = format!("scan of tokens {:016x} to {:016x}", req.lo, req.hi);
        // At local_quorum only the replicas in this node's region are asked.
        let (voters, required) = self.voters(cl, replicas)?;
        let timeout = self.config.request_timeout();
        let (tx, mut rx) = mpsc::unbounded_channel::<Result<ScanReply, RequestError>>();
        let mut outstanding = 0usize;
        for target in voters.iter().copied() {
            if target != self.id && !self.membership.is_alive(target) {
                continue;
            }
            outstanding += 1;
            let (node, req, tx) = (self.clone(), req.clone(), tx.clone());
            tokio::spawn(async move {
                let _ = tx.send(node.scan_from(target, req, timeout).await);
            });
        }
        drop(tx);
        let mut answers = Vec::new();
        let deadline = tokio::time::sleep(timeout);
        tokio::pin!(deadline);
        while answers.len() < required && outstanding > 0 {
            tokio::select! {
                Some(result) = rx.recv() => {
                    outstanding -= 1;
                    match result {
                        Ok(reply) => answers.push(reply),
                        Err(e) => tracing::debug!(error = %e, "replica scan failed"),
                    }
                }
                _ = &mut deadline => {
                    return Err(RequestError::Timeout { what: what.into(), required, answered: answers.len() })
                }
            }
        }
        if answers.len() < required {
            return Err(RequestError::InsufficientReplicas {
                what: what.into(),
                required,
                answered: answers.len(),
            });
        }
        Ok(answers)
    }

    /// One page of the scan from `cursor`: up to `limit` records (deleted keys included in
    /// the count, so the work per page is bounded), at the given consistency level.
    ///
    /// The page ends when it holds `limit` records or about [`MAX_SCAN_BYTES`], when a
    /// replica's answer was cut short, after [`MAX_INTERVALS_PER_PAGE`] intervals, or at the
    /// end of the ring. It can hold fewer than `limit` keys, or none, while `next` is set.
    pub async fn scan(
        self: &Arc<Self>,
        cursor: Cursor,
        limit: usize,
        cl: Consistency,
    ) -> Result<ScanPage, RequestError> {
        let ring = self.membership.current_ring();
        if ring.is_empty() {
            return Err(RequestError::Unavailable(
                "no node owns data yet; the cluster is still forming".into(),
            ));
        }
        let limit = limit.clamp(1, MAX_SCAN_LIMIT);
        let mut next = Some(cursor);
        let (mut seen, mut bytes, mut visited) = (0usize, 0usize, 0usize);
        let mut live = Vec::new();
        for (lo, hi, replicas) in intervals(&ring) {
            let Some(pos) = next.clone() else { break };
            if hi < pos.token {
                continue;
            }
            if visited == MAX_INTERVALS_PER_PAGE || seen >= limit || bytes >= MAX_SCAN_BYTES {
                break;
            }
            visited += 1;
            let (start, after) = if pos.token >= lo {
                (pos.token, pos.after)
            } else {
                (lo, None)
            };
            let req = ReplicaScan {
                lo: start,
                hi,
                after,
                limit: (limit - seen) as u32,
                max_bytes: (MAX_SCAN_BYTES - bytes) as u32,
            };
            let answers = self.scan_replicas(&replicas, req, cl).await?;
            let merged = merge_answers(answers, limit - seen, MAX_SCAN_BYTES - bytes);
            seen += merged.records.len();
            bytes += merged.bytes;
            next = if merged.complete {
                hi.checked_add(1).map(|token| Cursor { token, after: None })
            } else {
                let last = merged
                    .records
                    .last()
                    .expect("an incomplete merge holds at least one record");
                Some(Cursor::after_key(&last.key))
            };
            live.extend(merged.records.into_iter().filter(|r| !r.is_tombstone()));
            if !merged.complete {
                break;
            }
        }
        Ok(ScanPage {
            records: live,
            next,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tidedb_types::Timestamp;

    fn put(key: &str, value: &str, wall: u64) -> Record {
        Record::put(key, value, Timestamp::new(wall, 0, 1))
    }

    fn sorted(mut records: Vec<Record>) -> Vec<Record> {
        records.sort_by_key(position);
        records
    }

    fn keys(m: &Merged) -> Vec<String> {
        m.records
            .iter()
            .map(|r| String::from_utf8(r.key.clone()).unwrap())
            .collect()
    }

    #[test]
    fn cursor_round_trip_and_refusals() {
        let c = Cursor::parse("00a3f2c4e5b6d7e8.757365723a3432").unwrap();
        assert_eq!(c.token, 0x00a3_f2c4_e5b6_d7e8);
        assert_eq!(c.after.as_deref(), Some(&b"user:42"[..]));
        assert_eq!(c.to_string(), "00a3f2c4e5b6d7e8.757365723a3432");
        let c = Cursor::parse("ffffffffffffffff").unwrap();
        assert_eq!((c.token, c.after), (u64::MAX, None));
        assert_eq!(Cursor::START.to_string(), "0000000000000000");
        let longest = format!("0000000000000000.{}", "ab".repeat(MAX_KEY_LEN));
        assert_eq!(Cursor::parse(&longest).unwrap().to_string(), longest);
        let key = b"k\x00\xff".to_vec();
        let c = Cursor::after_key(&key);
        assert_eq!(Cursor::parse(&c.to_string()).unwrap(), c);
        for bad in [
            "",
            "00a3f2c4e5b6d7e",
            "00a3f2c4e5b6d7e8a",
            "00A3F2C4E5B6D7E8",
            "+0a3f2c4e5b6d7e8",
            "00a3f2c4e5b6d7e8.",
            "00a3f2c4e5b6d7e8.7",
            "00a3f2c4e5b6d7e8.75X3",
            "00a3f2c4e5b6d7e8.7573.65",
            "00a3f2c4e5b6d7e8.7A",
            "00a3f2c4e5b6d7e8 ",
            &format!("0000000000000000.{}", "ab".repeat(MAX_KEY_LEN + 1)),
        ] {
            assert!(Cursor::parse(bad).is_err(), "{bad:?} was accepted");
        }
    }

    #[test]
    fn merge_keeps_the_newest_version_of_each_key() {
        let a = ScanReply {
            records: sorted(vec![
                put("a", "old", 1),
                put("b", "new", 9),
                Record::tombstone("c", Timestamp::new(9, 0, 1)),
            ]),
            more: false,
        };
        let b = ScanReply {
            records: sorted(vec![
                put("a", "new", 5),
                put("b", "old", 2),
                put("c", "x", 3),
            ]),
            more: false,
        };
        let m = merge_answers(vec![a, b], 100, usize::MAX);
        assert!(m.complete);
        assert_eq!(m.records.len(), 3);
        let find = |k: &str| m.records.iter().find(|r| r.key == k.as_bytes()).unwrap();
        assert_eq!(find("a").value.as_deref(), Some(&b"new"[..]));
        assert_eq!(find("b").value.as_deref(), Some(&b"new"[..]));
        assert!(find("c").is_tombstone());
        let positions: Vec<_> = m.records.iter().map(position).collect();
        assert!(positions.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(m.bytes, 1 + 3 + 1 + 3 + 1);
    }

    #[test]
    fn merge_stops_at_a_short_answer() {
        // Ten keys in token order; one replica holds the even ones and was cut short after
        // the fourth of them, the other holds the odd ones and answered in full.
        let all = sorted((0..10).map(|i| put(&format!("k{i}"), "v", 1)).collect());
        let even: Vec<Record> = all.iter().step_by(2).cloned().collect();
        let odd: Vec<Record> = all.iter().skip(1).step_by(2).cloned().collect();
        let short = ScanReply {
            records: even[..4].to_vec(),
            more: true,
        };
        let full = ScanReply {
            records: odd,
            more: false,
        };
        let m = merge_answers(vec![short, full], 100, usize::MAX);
        assert!(!m.complete);
        // Up to and including the short answer's last record (the 7th key), nothing after.
        let expected: Vec<String> = all[..7]
            .iter()
            .map(|r| String::from_utf8(r.key.clone()).unwrap())
            .collect();
        assert_eq!(keys(&m), expected);
    }

    #[test]
    fn merge_honours_limit_and_bytes() {
        let all = sorted((0..10).map(|i| put(&format!("k{i}"), "vvvv", 1)).collect());
        let answer = || ScanReply {
            records: all.clone(),
            more: false,
        };
        let m = merge_answers(vec![answer(), answer()], 4, usize::MAX);
        assert_eq!((m.records.len(), m.complete), (4, false));
        // Each record is 6 bytes: the page stops once it holds 13 or more.
        let m = merge_answers(vec![answer()], 100, 13);
        assert_eq!((m.records.len(), m.bytes, m.complete), (3, 18, false));
        let m = merge_answers(vec![answer()], 10, usize::MAX);
        assert_eq!((m.records.len(), m.complete), (10, true));
        let m = merge_answers(vec![], 10, usize::MAX);
        assert_eq!((m.records.len(), m.complete), (0, true));
    }

    #[test]
    fn intervals_cover_the_ring_in_order() {
        let nodes: Vec<Uuid> = (1..=3).map(Uuid::from_u128).collect();
        let ring = Ring::new(
            nodes.iter().map(|n| (*n, crate::ring::tokens_for(*n, 16))),
            2,
        );
        let parts = intervals(&ring);
        assert_eq!(parts[0].0, 0);
        assert_eq!(parts.last().unwrap().1, u64::MAX);
        assert!(
            parts
                .windows(2)
                .all(|w| w[0].1.checked_add(1) == Some(w[1].0))
        );
        for (lo, hi, replicas) in &parts {
            assert!(lo <= hi);
            assert_eq!(replicas, &ring.replicas(*lo));
            assert_eq!(replicas, &ring.replicas(*hi));
        }
        let single = Ring::new([(nodes[0], crate::ring::tokens_for(nodes[0], 4))], 3);
        assert_eq!(intervals(&single), vec![(0, u64::MAX, vec![nodes[0]])]);
    }
}
