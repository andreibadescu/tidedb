//! Topology changes: joining with data streaming, decommissioning, and removing dead nodes.
//!
//! * **Join.** A new node enters as `joining`. Coordinators then send it a copy of every
//!   write for its future ranges (it is a *pending owner*), but reads do not use it yet. It
//!   pulls its future ranges from the current replicas, and only then becomes `up`. Without
//!   this step a quorum read could hit the empty new node and one stale replica and miss an
//!   acknowledged write.
//! * **Decommission.** The node becomes `leaving`, so writes also go to the nodes that will
//!   take over its ranges. It pushes its data to them, becomes `left`, and exits. It runs as a
//!   background task of the node: the request only waits for it, so a client that disconnects
//!   (an operator that restarts, a dropped `kubectl exec`) cannot stop it halfway, and a second
//!   request while it runs gets the same result.
//! * **Remove.** For a node that died for good: another node marks it `left` on its behalf,
//!   and the nodes that take over its ranges pull them from the remaining replicas.

use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use tidedb_types::api::OperationResponse;
use uuid::Uuid;

use crate::error::RequestError;
use crate::membership::Status;
use crate::node::Node;
use crate::protocol::{GOSSIP, GossipMsg, GossipReply};
use crate::ring::Ring;

/// A decommission in progress; every request for it awaits a clone.
pub(crate) type DecommissionRun =
    Shared<BoxFuture<'static, Result<OperationResponse, RequestError>>>;

impl Node {
    /// Pushes this node's view to every live peer right away (instead of waiting for gossip
    /// to spread it), so they all know about a state change before data moves.
    pub(crate) async fn announce(self: &Arc<Self>) {
        let msg = GossipMsg {
            cluster: self.config.cluster_name.clone(),
            members: self.membership.snapshot(),
        };
        let timeout = self.config.request_timeout();
        let peers = self.membership.live_peers();
        let calls = peers.iter().map(|p| {
            self.transport
                .call::<_, GossipReply>(&p.peer_addr, GOSSIP, &msg, timeout)
        });
        for (peer, reply) in peers.iter().zip(futures::future::join_all(calls).await) {
            match reply {
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(peer = %peer.peer_addr, error = %e, "could not announce a state change to a peer")
                }
            }
        }
    }

    /// Streams this node's future ranges from their current replicas (called while `joining`).
    pub(crate) async fn bootstrap(self: &Arc<Self>) -> anyhow::Result<()> {
        self.announce().await;
        let arcs = Ring::gained_arcs(
            &self.membership.current_ring(),
            &self.membership.future_ring(),
            self.id,
        );
        if arcs.is_empty() {
            return Ok(());
        }
        tracing::info!(
            ranges = arcs.len(),
            "joining: streaming this node's share of the data"
        );
        let report = self.repair_gained(arcs).await;
        tracing::info!(
            records = report.records_transferred,
            errors = report.errors,
            "joining: streaming finished"
        );
        Ok(())
    }

    /// Hands this node's data to the nodes that take over its ranges, then leaves the cluster
    /// and asks the process to exit. The work runs as a background task of the node; this waits
    /// for it, joining the one already running if there is one. Dropping the returned future
    /// (a client that disconnects) does not stop it.
    pub async fn decommission(self: &Arc<Self>) -> Result<OperationResponse, RequestError> {
        let run = {
            let mut slot = self.decommission_run.lock().unwrap();
            match slot.as_ref() {
                Some(run) => run.clone(),
                None => {
                    let (done, result) = tokio::sync::oneshot::channel();
                    let node = self.clone();
                    // A background loop of the node: it stops when the node stops or crashes,
                    // not when a request goes away.
                    self.spawn_loop("decommission", |_| async move {
                        let outcome = node.run_decommission().await;
                        *node.decommission_run.lock().unwrap() = None;
                        let _ = done.send(outcome);
                    });
                    let run = async move {
                        result.await.unwrap_or_else(|_| {
                            Err(RequestError::Unavailable(
                                "the node stopped before the decommission finished".into(),
                            ))
                        })
                    }
                    .boxed()
                    .shared();
                    *slot = Some(run.clone());
                    run
                }
            }
        };
        run.await
    }

    async fn run_decommission(self: &Arc<Self>) -> Result<OperationResponse, RequestError> {
        let me = self.membership.me();
        if me.status != Status::Up {
            return Err(RequestError::Invalid(format!(
                "node is {}; only an up node can be decommissioned",
                me.status.as_str()
            )));
        }
        if self.membership.current_ring().nodes().len() < 2 {
            return Err(RequestError::Invalid(
                "cannot decommission the last node of the cluster".into(),
            ));
        }
        tracing::info!("decommission: leaving the cluster");
        if let Some(change) = self
            .membership
            .set_status(Status::Leaving, self.hlc.wall_ms())
        {
            self.on_ring_change(change);
        }
        self.announce().await;
        let (current, future) = (
            self.membership.current_ring(),
            self.membership.future_ring(),
        );
        let mut transferred = 0;
        let mut errors = 0;
        for peer in self.membership.live_peers() {
            // Ranges `peer` takes over that this node holds.
            let arcs: Vec<_> = Ring::gained_arcs(&current, &future, peer.id)
                .into_iter()
                .filter(|(_, sources)| sources.contains(&self.id))
                .map(|(range, _)| (range, vec![peer.id]))
                .collect();
            if arcs.is_empty() {
                continue;
            }
            let _guard = self.repair_lock.lock().await;
            for (range, _) in arcs {
                match self.repair_range(range, peer.id).await {
                    Ok(o) => transferred += o.pushed + o.pulled,
                    Err(e) => {
                        errors += 1;
                        tracing::warn!(%range, peer = %peer.peer_addr, error = %e, "decommission: streaming a range failed")
                    }
                }
            }
        }
        if errors > 0 {
            if let Some(change) = self.membership.set_status(Status::Up, self.hlc.wall_ms()) {
                self.on_ring_change(change);
            }
            self.announce().await;
            return Err(RequestError::Unavailable(format!(
                "decommission aborted: {errors} ranges could not be handed over; the node stays up"
            )));
        }
        if let Some(change) = self.membership.set_status(Status::Left, self.hlc.wall_ms()) {
            self.on_ring_change(change);
        }
        self.update_identity(|id| id.decommissioned = true);
        self.announce().await;
        tracing::info!(
            records = transferred,
            "decommission: data handed over; this node has left the cluster"
        );
        let node = self.clone();
        tokio::spawn(async move {
            // Give gossip a few rounds to spread the news before the process goes away.
            tokio::time::sleep(node.config.gossip_interval() * 3).await;
            node.request_exit();
        });
        Ok(OperationResponse {
            operation: "decommission".into(),
            status: "completed".into(),
            detail: Some(format!(
                "{transferred} records handed over; the node will now exit"
            )),
        })
    }

    /// Removes a member that is permanently down. The nodes that take over its ranges pull
    /// them from the remaining replicas.
    pub async fn remove_member(
        self: &Arc<Self>,
        id: Uuid,
    ) -> Result<OperationResponse, RequestError> {
        let member = self.membership.get(id).ok_or_else(|| {
            RequestError::Invalid(format!("node {id} is not a member of this cluster"))
        })?;
        if id == self.id {
            return Err(RequestError::Invalid(
                "a node cannot remove itself; use decommission".into(),
            ));
        }
        if member.alive && member.state.status != Status::Left {
            return Err(RequestError::Invalid(format!(
                "node {id} is {}; only dead nodes can be removed. Decommission a live node instead",
                member.state.status.as_str()
            )));
        }
        let change = self
            .membership
            .mark_left(id, self.hlc.wall_ms())
            .map_err(RequestError::Invalid)?;
        tracing::warn!(node = %Node::short_id(id), "removed a dead node from the cluster");
        if let Some(change) = change {
            self.on_ring_change(change);
        }
        self.announce().await;
        Ok(OperationResponse {
            operation: "remove".into(),
            status: "completed".into(),
            detail: Some(format!(
                "node {id} marked as left; its ranges are being repaired onto the remaining nodes"
            )),
        })
    }

    /// Waits until no repair or transfer is running (used by tests and operators).
    pub async fn wait_idle(&self, timeout: Duration) -> bool {
        tokio::time::timeout(timeout, self.repair_lock.lock())
            .await
            .is_ok()
    }
}
