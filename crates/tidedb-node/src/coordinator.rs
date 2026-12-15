//! The coordinator: any node can take any request and talk to the key's replicas.
//!
//! Writes go to every replica in parallel; the client gets an answer as soon as the
//! consistency level is met (`one` = 1, `quorum` = majority, `all` = N, `local_quorum` = a
//! majority of the replicas in the coordinator's region). Reads ask every live replica that
//! counts, answer once enough have replied, return the newest version, and quietly fix
//! replicas that answered with an older one (read repair).
//!
//! Quorums are strict: only the key's real replicas count, never stand-ins. That keeps the
//! guarantee that a `quorum` read sees the latest `quorum` write (R + W > N).

use std::sync::Arc;
use std::time::Duration;

use tidedb_types::{Consistency, Record};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::error::RequestError;
use crate::node::{Node, WriteOutcome};
use crate::protocol::{READ, ReadReply, ReplicaRead, ReplicaWrite, WRITE, WriteAck};
use crate::ring::Ring;
use crate::transport::PeerError;

/// Who must store a key: replicas count towards the consistency level; pending owners
/// (joining nodes, or new owners while a node leaves) get a copy that does not count.
pub struct Placement {
    pub replicas: Vec<Uuid>,
    pub pending: Vec<Uuid>,
}

/// The replicas whose answers count towards `cl`, and how many of them must answer. At
/// `local_quorum` only the replicas in `region` (the coordinator's) count; with none there the
/// request cannot succeed, so it fails as unavailable and says why.
pub(crate) fn voters(
    cl: Consistency,
    replicas: &[Uuid],
    ring: &Ring,
    region: &str,
) -> Result<(Vec<Uuid>, usize), RequestError> {
    if cl != Consistency::LocalQuorum {
        return Ok((replicas.to_vec(), cl.required(replicas.len())));
    }
    let local: Vec<Uuid> = replicas
        .iter()
        .copied()
        .filter(|r| ring.region_of(*r) == region)
        .collect();
    if local.is_empty() {
        let name = if region.is_empty() {
            "the nodes without a region".to_string()
        } else {
            format!("region '{region}'")
        };
        return Err(RequestError::Unavailable(format!(
            "local_quorum counts only this node's region, and {name} holds no replica of this key; use quorum, or send the request to a node in a region that holds copies"
        )));
    }
    let required = cl.required(local.len());
    Ok((local, required))
}

impl Node {
    pub fn placement(&self, key: &[u8]) -> Placement {
        let token = tidedb_storage::token(key);
        let replicas = self.membership.current_ring().replicas(token);
        let pending = self
            .membership
            .future_ring()
            .replicas(token)
            .into_iter()
            .filter(|id| !replicas.contains(id))
            .collect();
        Placement { replicas, pending }
    }

    /// [`voters`] for this node's region and current ring.
    pub(crate) fn voters(
        &self,
        cl: Consistency,
        replicas: &[Uuid],
    ) -> Result<(Vec<Uuid>, usize), RequestError> {
        voters(
            cl,
            replicas,
            &self.membership.current_ring(),
            &self.config.region,
        )
    }

    /// Sends records to one replica (or stores them locally if the replica is this node).
    pub async fn replicate_to(
        &self,
        target: Uuid,
        records: Vec<Record>,
        timeout: Duration,
    ) -> Result<(), RequestError> {
        let result = self.replicate_to_inner(target, records, timeout).await;
        self.metrics
            .replica_requests
            .inc(&["write", if result.is_ok() { "ok" } else { "error" }]);
        result
    }

    async fn replicate_to_inner(
        &self,
        target: Uuid,
        records: Vec<Record>,
        timeout: Duration,
    ) -> Result<(), RequestError> {
        if target == self.id {
            return self.local_put(records).await;
        }
        let addr = self
            .membership
            .peer_addr(target)
            .ok_or_else(|| RequestError::Internal(format!("unknown node {target}")))?;
        self.transport
            .call::<_, WriteAck>(&addr, WRITE, &ReplicaWrite { records }, timeout)
            .await
            .map(|_| ())
            .map_err(peer_error)
    }

    async fn read_from(
        &self,
        target: Uuid,
        key: Vec<u8>,
        timeout: Duration,
    ) -> Result<Option<Record>, RequestError> {
        let result = self.read_from_inner(target, key, timeout).await;
        self.metrics
            .replica_requests
            .inc(&["read", if result.is_ok() { "ok" } else { "error" }]);
        result
    }

    async fn read_from_inner(
        &self,
        target: Uuid,
        key: Vec<u8>,
        timeout: Duration,
    ) -> Result<Option<Record>, RequestError> {
        if target == self.id {
            return self.local_get(key).await;
        }
        let addr = self
            .membership
            .peer_addr(target)
            .ok_or_else(|| RequestError::Internal(format!("unknown node {target}")))?;
        self.transport
            .call::<_, ReadReply>(&addr, READ, &ReplicaRead { key }, timeout)
            .await
            .map(|r| r.record)
            .map_err(peer_error)
    }

    /// Replica side of a write: move the clock past the received timestamps, then store.
    pub async fn handle_replica_write(&self, req: ReplicaWrite) -> Result<WriteAck, String> {
        for r in &req.records {
            if self.hlc.observe(r.ts).is_some() {
                self.metrics.clock_drift_warnings.inc();
            }
        }
        let stored = req.records.len();
        self.local_put(req.records)
            .await
            .map_err(|e| e.to_string())?;
        Ok(WriteAck { stored })
    }

    pub async fn handle_replica_read(&self, req: ReplicaRead) -> Result<ReadReply, String> {
        self.local_get(req.key)
            .await
            .map(|record| ReadReply { record })
            .map_err(|e| e.to_string())
    }

    /// Writes a value (`Some`) or a tombstone (`None`) at the given consistency level.
    pub async fn write(
        self: &Arc<Self>,
        key: Vec<u8>,
        value: Option<Vec<u8>>,
        cl: Consistency,
    ) -> Result<WriteOutcome, RequestError> {
        let ts = self.hlc.now();
        let record = Record { key, ts, value };
        record.validate()?;
        let Placement { replicas, pending } = self.placement(&record.key);
        if replicas.is_empty() {
            return Err(RequestError::Unavailable(
                "no node owns this key yet; the cluster is still forming".into(),
            ));
        }
        let (voters, required) = self.voters(cl, &replicas)?;
        let timeout = self.config.request_timeout();
        let (tx, mut rx) = mpsc::unbounded_channel::<bool>();
        let mut outstanding = 0usize;
        for target in replicas.iter().copied().chain(pending.iter().copied()) {
            let counts = voters.contains(&target);
            if target != self.id && !self.membership.is_alive(target) {
                // Known to be down: keep a hint and deliver it when the node is back.
                self.store_hint(target, record.clone());
                continue;
            }
            if counts {
                outstanding += 1;
            }
            let node = self.clone();
            let record = record.clone();
            let tx = tx.clone();
            // Each send runs to completion even after the client has its answer, so slower
            // replicas still get the write (or a hint is stored for them).
            tokio::spawn(async move {
                let result = node
                    .replicate_to(target, vec![record.clone()], timeout)
                    .await;
                if let Err(e) = &result {
                    tracing::debug!(target = %Node::short_id(target), error = %e, "replica write failed; storing a hint");
                    node.store_hint(target, record);
                }
                if counts {
                    let _ = tx.send(result.is_ok());
                }
            });
        }
        drop(tx);
        let mut acks = 0usize;
        let deadline = tokio::time::sleep(timeout);
        tokio::pin!(deadline);
        while acks < required && outstanding > 0 {
            tokio::select! {
                Some(ok) = rx.recv() => {
                    outstanding -= 1;
                    acks += ok as usize;
                }
                _ = &mut deadline => return Err(RequestError::Timeout { what: "write".into(), required, answered: acks }),
            }
        }
        if acks < required {
            return Err(RequestError::InsufficientReplicas {
                what: "write".into(),
                required,
                answered: acks,
            });
        }
        Ok(WriteOutcome { ts, acks })
    }

    /// Reads the newest version of a key at the given consistency level.
    pub async fn read(
        self: &Arc<Self>,
        key: Vec<u8>,
        cl: Consistency,
    ) -> Result<Option<Record>, RequestError> {
        let replicas = self.placement(&key).replicas;
        if replicas.is_empty() {
            return Err(RequestError::Unavailable(
                "no node owns this key yet; the cluster is still forming".into(),
            ));
        }
        // At local_quorum only the replicas in this node's region are asked.
        let (voters, required) = self.voters(cl, &replicas)?;
        let timeout = self.config.request_timeout();
        let (tx, mut rx) =
            mpsc::unbounded_channel::<(Uuid, Result<Option<Record>, RequestError>)>();
        let mut outstanding = 0usize;
        for target in voters.iter().copied() {
            if target != self.id && !self.membership.is_alive(target) {
                continue;
            }
            outstanding += 1;
            let (node, key, tx) = (self.clone(), key.clone(), tx.clone());
            tokio::spawn(async move {
                let result = node.read_from(target, key, timeout).await;
                let _ = tx.send((target, result));
            });
        }
        drop(tx);
        let mut answers: Vec<(Uuid, Option<Record>)> = Vec::new();
        let deadline = tokio::time::sleep(timeout);
        tokio::pin!(deadline);
        while answers.len() < required && outstanding > 0 {
            tokio::select! {
                Some((target, result)) = rx.recv() => {
                    outstanding -= 1;
                    if let Ok(record) = result {
                        answers.push((target, record));
                    }
                }
                _ = &mut deadline => {
                    return Err(RequestError::Timeout { what: "read".into(), required, answered: answers.len() })
                }
            }
        }
        if answers.len() < required {
            return Err(RequestError::InsufficientReplicas {
                what: "read".into(),
                required,
                answered: answers.len(),
            });
        }
        let best = answers
            .iter()
            .fold(None, |best, (_, r)| Record::newest(best, r.clone()));
        if best.is_some() {
            let node = self.clone();
            let best = best.clone().unwrap();
            // Read repair, in the background: wait briefly for the remaining replicas, then
            // send the newest version to every replica that answered with something older.
            tokio::spawn(async move {
                let _ = tokio::time::timeout(timeout, async {
                    while let Some((target, result)) = rx.recv().await {
                        if let Ok(record) = result {
                            answers.push((target, record));
                        }
                    }
                })
                .await;
                for (target, record) in answers {
                    if record.as_ref().is_none_or(|r| r.ts < best.ts) {
                        tracing::debug!(target = %Node::short_id(target), "read repair: sending the newest version to a stale replica");
                        node.metrics.read_repairs.inc();
                        let _ = node.replicate_to(target, vec![best.clone()], timeout).await;
                    }
                }
            });
        }
        Ok(best)
    }

    /// Keeps a write for a replica that could not be reached.
    pub(crate) fn store_hint(&self, target: Uuid, record: Record) {
        if target != self.id {
            if self.hints.append(target, record, self.hlc.wall_ms()) {
                self.metrics.hints_stored.inc();
            } else {
                self.metrics.hints_dropped.inc();
            }
        }
    }

    /// Delivers waiting hints to every target that is up again.
    pub(crate) async fn deliver_hints(&self) {
        use crate::membership::Status;
        for target in self.hints.targets() {
            match self.membership.get(target) {
                None => self.hints.drop_target(target),
                Some(m) if m.state.status == Status::Left => self.hints.drop_target(target),
                Some(m) if !m.alive => {}
                Some(_) => {
                    if let Err(e) = self.deliver_hints_to(target).await {
                        tracing::debug!(target = %Node::short_id(target), error = %e, "hint delivery failed; will retry");
                    }
                }
            }
        }
    }

    async fn deliver_hints_to(&self, target: Uuid) -> Result<(), RequestError> {
        let loaded = self
            .hints
            .load(target, self.hlc.wall_ms())
            .map_err(|e| RequestError::Internal(e.to_string()))?;
        self.metrics.hints_dropped.add(loaded.expired as u64);
        if loaded.expired > 0 {
            tracing::warn!(target = %Node::short_id(target), expired = loaded.expired, "dropped hints older than the hint window; repair will fix them");
        }
        let total = loaded.records.len();
        for batch in loaded.records.chunks(100) {
            self.replicate_to(target, batch.to_vec(), self.config.request_timeout())
                .await?;
        }
        self.hints
            .commit(target)
            .map_err(|e| RequestError::Internal(e.to_string()))?;
        if total > 0 {
            self.metrics.hints_delivered.add(total as u64);
            tracing::info!(target = %Node::short_id(target), hints = total, "delivered hints");
        }
        Ok(())
    }
}

fn peer_error(e: PeerError) -> RequestError {
    RequestError::Unavailable(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ring::{Location, Replication, tokens_for};

    #[test]
    fn local_quorum_counts_only_the_coordinators_region() {
        let ids: Vec<Uuid> = (1..=6).map(Uuid::from_u128).collect();
        let ring = Ring::with_locations(
            ids.iter().enumerate().map(|(i, id)| {
                let region = if i < 3 { "eu" } else { "us" };
                (*id, Location::new(region, ""), tokens_for(*id, 8))
            }),
            Replication::Each(3),
        );
        let replicas = ring.replicas(42);
        assert_eq!(replicas.len(), 6);
        let (eu, required) = voters(Consistency::LocalQuorum, &replicas, &ring, "eu").unwrap();
        assert_eq!(required, 2);
        let mut eu_sorted = eu.clone();
        eu_sorted.sort();
        assert_eq!(eu_sorted, ids[..3]);
        let (all, required) = voters(Consistency::Quorum, &replicas, &ring, "eu").unwrap();
        assert_eq!((all.len(), required), (6, 4), "quorum counts every replica");
        assert_eq!(
            voters(Consistency::All, &replicas, &ring, "eu").unwrap().1,
            6
        );
        assert_eq!(
            voters(Consistency::One, &replicas, &ring, "us").unwrap().1,
            1
        );
        // A coordinator whose region holds no replica of the key.
        let err = voters(Consistency::LocalQuorum, &replicas, &ring, "ap").unwrap_err();
        assert!(
            matches!(&err, RequestError::Unavailable(m) if m.contains("region 'ap'")),
            "{err}"
        );
        let err = voters(Consistency::LocalQuorum, &replicas, &ring, "").unwrap_err();
        assert!(
            matches!(&err, RequestError::Unavailable(m) if m.contains("without a region")),
            "{err}"
        );
        assert_eq!(
            voters(Consistency::Quorum, &replicas, &ring, "ap")
                .unwrap()
                .1,
            4
        );
    }
}
