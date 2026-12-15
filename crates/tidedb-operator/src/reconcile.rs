//! One reconcile pass: read the resource, the StatefulSet, its volume claims and the member
//! list, take the step [`plan::decide`] chooses, and write the status.
//!
//! Kubernetes and the nodes are reached through the [`Kubernetes`] and [`Nodes`] traits, so
//! the tests drive real nodes with an in-memory Kubernetes.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tidedb_types::api::ClusterStatus;

use crate::crd::{Decommissioning, Phase, TideDBCluster, TideDBClusterStatus};
use crate::plan::{self, Claim, Observed, Request, StatefulSetView, Step};

/// When to look again while something is in progress.
pub const BUSY_REQUEUE: Duration = Duration::from_secs(2);
/// When to look again while the cluster is stable.
pub const IDLE_REQUEUE: Duration = Duration::from_secs(30);

/// What the operator does with the Kubernetes API.
pub trait Kubernetes: Send + Sync + 'static {
    /// The TideDBCluster this operator manages.
    fn cluster(&self) -> impl Future<Output = anyhow::Result<TideDBCluster>> + Send;
    fn stateful_set(
        &self,
        name: &str,
    ) -> impl Future<Output = anyhow::Result<StatefulSetView>> + Send;
    /// Sets the StatefulSet's replica count (through its scale subresource).
    fn scale(&self, name: &str, replicas: i32) -> impl Future<Output = anyhow::Result<()>> + Send;
    /// The volume claims `data-<statefulset>-<ordinal>`.
    fn claims(&self, statefulset: &str) -> impl Future<Output = anyhow::Result<Vec<Claim>>> + Send;
    fn delete_claim(&self, name: &str) -> impl Future<Output = anyhow::Result<()>> + Send;
    fn set_status(
        &self,
        status: &TideDBClusterStatus,
    ) -> impl Future<Output = anyhow::Result<()>> + Send;
    /// Records an event on the TideDBCluster; failures are only logged.
    fn event(&self, warning: bool, reason: &str, note: &str) -> impl Future<Output = ()> + Send;
}

/// What the operator does with the TideDB nodes.
pub trait Nodes: Send + Sync + 'static {
    /// `GET /v1/cluster` through the client Service.
    fn members(&self) -> impl Future<Output = anyhow::Result<ClusterStatus>> + Send;
    /// `POST /v1/admin/decommission` to the node at `address` (its advertised client address);
    /// returns the node's description of the result.
    fn decommission(&self, address: &str) -> impl Future<Output = anyhow::Result<String>> + Send;
}

/// The decommission request this process sent for the recorded node.
struct Sent {
    node_id: String,
    task: Option<tokio::task::JoinHandle<()>>,
    failed: Option<(Instant, String)>,
    detail: Option<String>,
}

pub struct Reconciler<K, N> {
    kube: Arc<K>,
    nodes: Arc<N>,
    sent: Arc<Mutex<Option<Sent>>>,
    retry_after: Duration,
}

impl<K, N> Drop for Reconciler<K, N> {
    fn drop(&mut self) {
        // An operator that stops takes its open request with it (the node keeps going).
        if let Some(task) = self
            .sent
            .lock()
            .unwrap()
            .as_mut()
            .and_then(|s| s.task.take())
        {
            task.abort();
        }
    }
}

fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

impl<K: Kubernetes, N: Nodes> Reconciler<K, N> {
    pub fn new(kube: Arc<K>, nodes: Arc<N>) -> Self {
        Self {
            kube,
            nodes,
            sent: Arc::new(Mutex::new(None)),
            retry_after: plan::RETRY_AFTER,
        }
    }

    /// Retries a failed decommission after `delay` instead of [`plan::RETRY_AFTER`] (tests).
    pub fn with_retry_after(mut self, delay: Duration) -> Self {
        self.retry_after = delay;
        self
    }

    /// The request state for the recorded node.
    fn request(&self, record: Option<&Decommissioning>) -> Request {
        let sent = self.sent.lock().unwrap();
        match (sent.as_ref(), record) {
            (Some(s), Some(d)) if s.node_id == d.node_id => {
                if s.task.as_ref().is_some_and(|t| !t.is_finished()) {
                    Request::Open
                } else if let Some((at, message)) = &s.failed {
                    Request::Failed {
                        message: message.clone(),
                        ago: at.elapsed(),
                    }
                } else {
                    Request::None
                }
            }
            _ => Request::None,
        }
    }

    /// Sends the decommission request for `d` to `address` from a background task, unless one
    /// is open. Its outcome shows up in the member list; a failure is also kept for the status
    /// message and the retry delay, and reported as a Warning event.
    fn send(&self, d: &Decommissioning, address: String) {
        let mut sent = self.sent.lock().unwrap();
        let previous = sent.take().filter(|s| s.node_id == d.node_id);
        if let Some(s) = &previous
            && s.task.as_ref().is_some_and(|t| !t.is_finished())
        {
            *sent = previous;
            return;
        }
        let (nodes, kube, slot) = (self.nodes.clone(), self.kube.clone(), self.sent.clone());
        let (pod, node_id) = (d.pod.clone(), d.node_id.clone());
        tracing::info!(%pod, node = short(&node_id), %address, "sending the decommission request");
        let task = tokio::spawn(async move {
            let result = nodes.decommission(&address).await;
            if let Some(s) = slot
                .lock()
                .unwrap()
                .as_mut()
                .filter(|s| s.node_id == node_id)
            {
                match &result {
                    Ok(detail) => {
                        s.failed = None;
                        s.detail = Some(detail.clone());
                    }
                    Err(e) => s.failed = Some((Instant::now(), format!("{e:#}"))),
                }
            }
            match result {
                Ok(detail) => tracing::info!(%pod, %detail, "decommission finished"),
                Err(e) => {
                    tracing::warn!(%pod, error = %format!("{e:#}"), "decommission failed");
                    let note = format!("decommissioning {pod} failed: {e:#}; it will be retried");
                    kube.event(true, "DecommissionFailed", &note).await;
                }
            }
        });
        *sent = Some(Sent {
            node_id: d.node_id.clone(),
            task: Some(task),
            failed: previous.as_ref().and_then(|s| s.failed.clone()),
            detail: None,
        });
    }

    /// One pass. Returns when to look again.
    pub async fn reconcile(&self) -> anyhow::Result<Duration> {
        let cr = self.kube.cluster().await?;
        let name = cr.spec.stateful_set.clone();
        let sts = self.kube.stateful_set(&name).await?;
        let claims = self.kube.claims(&name).await?;
        let cluster = self.nodes.members().await;
        let unreadable = cluster.as_ref().err().map(|e| format!("{e:#}"));
        let members = match (&cluster, &unreadable) {
            (Ok(c), _) => Ok(&c.members[..]),
            (Err(_), Some(e)) => Err(e.as_str()),
            (Err(_), None) => unreachable!(),
        };
        let old = cr.status.clone().unwrap_or_default();
        let record = old.decommissioning.clone();
        let request = self.request(record.as_ref());
        let step = plan::decide(&Observed {
            statefulset: &name,
            desired: cr.spec.replicas,
            sts: &sts,
            claims: &claims,
            members,
            decommissioning: record.as_ref(),
            request: &request,
            retry_after: self.retry_after,
        });
        tracing::debug!(?step, "reconcile");

        let mut status = TideDBClusterStatus {
            phase: None,
            message: None,
            replicas: Some(sts.replicas),
            ready_replicas: Some(sts.ready_replicas),
            selector: Some(sts.selector.clone()),
            decommissioning: record.clone(),
            observed_generation: cr.metadata.generation,
        };
        let address_of = |id: &str| {
            cluster.as_ref().ok().and_then(|c| {
                c.members
                    .iter()
                    .find(|m| m.node_id == id)
                    .map(|m| m.address.clone())
            })
        };
        let (phase, message) = match step {
            Step::Wait(phase, message) => (phase, message),
            Step::Scale(n) => {
                self.kube.scale(&name, n).await?;
                status.replicas = Some(n);
                if n > sts.replicas {
                    let note = format!("raised {name} from {} to {n} replicas", sts.replicas);
                    tracing::info!(statefulset = %name, replicas = n, "scaling out");
                    self.kube.event(false, "ScalingOut", &note).await;
                    (Phase::ScalingOut, note)
                } else {
                    let pod = record.as_ref().map_or("a pod", |d| d.pod.as_str());
                    let detail = self.detail();
                    let note = format!(
                        "{pod} left the cluster{}; lowered {name} to {n} replicas",
                        detail.map(|d| format!(" ({d})")).unwrap_or_default()
                    );
                    tracing::info!(statefulset = %name, replicas = n, %pod, "removing a decommissioned pod");
                    self.kube.event(false, "PodRemoved", &note).await;
                    (Phase::ScalingIn, note)
                }
            }
            Step::Begin(d) => {
                let rf = cluster.as_ref().map(|c| c.replication_factor).unwrap_or(0);
                let note = format!(
                    "decommissioning {} (node {}) before removing it",
                    d.pod,
                    short(&d.node_id)
                );
                // Record the choice before acting on it, so a restarted operator follows it.
                status.decommissioning = Some(d.clone());
                status.phase = Some(Phase::ScalingIn);
                status.message = Some(note.clone());
                self.kube.set_status(&status).await?;
                self.kube.event(false, "Decommissioning", &note).await;
                if (cr.spec.replicas as usize) < rf {
                    let warning = format!(
                        "{} replicas is below the replication factor ({rf}): every node will hold every key",
                        cr.spec.replicas
                    );
                    self.kube
                        .event(true, "BelowReplicationFactor", &warning)
                        .await;
                }
                match address_of(&d.node_id) {
                    Some(address) => self.send(&d, address),
                    None => anyhow::bail!("node {} has no address", d.node_id),
                }
                (Phase::ScalingIn, note)
            }
            Step::Send => {
                let d = record
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("no pod is recorded for decommissioning"))?;
                let address = address_of(&d.node_id)
                    .ok_or_else(|| anyhow::anyhow!("node {} has no address", d.node_id))?;
                self.send(d, address);
                (
                    Phase::ScalingIn,
                    format!(
                        "decommissioning {} (node {}): request sent",
                        d.pod,
                        short(&d.node_id)
                    ),
                )
            }
            Step::DeleteClaim(claim) => {
                self.kube.delete_claim(&claim).await?;
                let note = format!("deleted the volume claim {claim}");
                tracing::info!(%claim, "deleted a volume claim");
                self.kube.event(false, "VolumeClaimDeleted", &note).await;
                (Phase::ScalingIn, note)
            }
            Step::Finish => {
                let pod = record.as_ref().map_or("the pod", |d| d.pod.as_str());
                status.decommissioning = None;
                *self.sent.lock().unwrap() = None;
                let note = format!(
                    "{pod} is removed: its node left the cluster and its volume claim is deleted"
                );
                self.kube.event(false, "Decommissioned", &note).await;
                (Phase::ScalingIn, note)
            }
            Step::Cancel => {
                let pod = record.as_ref().map_or("the pod", |d| d.pod.as_str());
                status.decommissioning = None;
                *self.sent.lock().unwrap() = None;
                let note = format!("spec.replicas is {} again: {pod} stays", cr.spec.replicas);
                self.kube.event(false, "ScaleInCancelled", &note).await;
                (Phase::Stable, note)
            }
        };
        status.phase = Some(phase);
        status.message = Some(message);
        if cr.status.as_ref() != Some(&status) {
            self.kube.set_status(&status).await?;
        }
        Ok(if phase == Phase::Stable {
            IDLE_REQUEUE
        } else {
            BUSY_REQUEUE
        })
    }

    /// What the node said when its decommission finished, if this process sent the request.
    fn detail(&self) -> Option<String> {
        self.sent
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|s| s.detail.clone())
    }
}
