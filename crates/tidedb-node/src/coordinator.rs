//! The coordinator: any node can take any request and talk to the key's replicas.
//!
//! Writes go to every replica in parallel; the client gets an answer as soon as the
//! consistency level is met (`one` = 1, `quorum` = majority, `all` = N). Reads ask every live
//! replica, answer once enough have replied, return the newest version, and quietly fix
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
use crate::transport::PeerError;

/// Who must store a key: replicas count towards the consistency level; pending owners
/// (joining nodes, or new owners while a node leaves) get a copy that does not count.
pub struct Placement {
    pub replicas: Vec<Uuid>,
    pub pending: Vec<Uuid>,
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
        let required = cl.required(replicas.len());
        let timeout = self.config.request_timeout();
        let (tx, mut rx) = mpsc::unbounded_channel::<bool>();
        let mut outstanding = 0usize;
        for target in replicas.iter().copied().chain(pending.iter().copied()) {
            let counts = replicas.contains(&target);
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
        let required = cl.required(replicas.len());
        let timeout = self.config.request_timeout();
        let (tx, mut rx) =
            mpsc::unbounded_channel::<(Uuid, Result<Option<Record>, RequestError>)>();
        let mut outstanding = 0usize;
        for target in replicas.iter().copied() {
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
