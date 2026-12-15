//! The operator against real in-process TideDB nodes and an in-memory Kubernetes API.
//!
//! The fake StatefulSet behaves like the real one: lowering its replica count stops the
//! highest nodes ("pods"), raising it starts new ones, and each pod keeps its data directory
//! (its "volume claims", one per claim template) until the operator deletes the claims. Pods
//! advertise `tidedb-<n>.tidedb-peer.test:<port>`, as on Kubernetes, and every node listens on
//! 127.0.0.1. Like the API server, the fake keeps a `resourceVersion` that changes with every
//! change of the resource or the StatefulSet, and refuses writes based on an older one.

use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tidedb_node::auth::hash_field;
use tidedb_node::config::{TlsMode, WalSync};
use tidedb_node::{Config, RunningNode, StartOptions};
use tidedb_operator::crd::{Phase, TideDBCluster, TideDBClusterSpec, TideDBClusterStatus};
use tidedb_operator::health::{self, Health};
use tidedb_operator::k8s::claim_ordinal;
use tidedb_operator::nodes::HttpNodes;
use tidedb_operator::plan::{Claim, StatefulSetView};
use tidedb_operator::reconcile::{CONFLICT_REQUEUE, Conflict, Kubernetes, Nodes, Reconciler};
use tidedb_types::Consistency;
use tidedb_types::api::ClusterStatus;
use tokio::time::Instant;

const STS: &str = "tidedb";
const DEADLINE: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------------------------
// In-memory Kubernetes

/// Runs right after a read, on the live state (another writer acting between the operator's
/// read and its write); returns true once it acted, and is then removed.
type Hook = Box<dyn FnMut(&mut State) -> bool + Send>;

struct State {
    cr: TideDBCluster,
    sts: StatefulSetView,
    /// Volume claims by name; `true` once deletion was requested.
    claims: BTreeMap<String, bool>,
    events: Vec<(bool, String, String)>,
    statuses: Vec<TideDBClusterStatus>,
    /// The last resourceVersion handed out, for the resource and the StatefulSet alike.
    version: u64,
    /// Writes refused because the object changed since it was read.
    refused: Vec<&'static str>,
    after_cluster_read: Option<Hook>,
    after_sts_read: Option<Hook>,
    /// Makes reading the resource fail with this error.
    fail_reads: Option<String>,
}

impl State {
    fn next_version(&mut self) -> String {
        self.version += 1;
        self.version.to_string()
    }

    /// The resource changed (spec or status).
    fn touch_cr(&mut self) {
        self.cr.metadata.resource_version = Some(self.next_version());
    }

    /// The StatefulSet changed (spec or status).
    fn touch_sts(&mut self) {
        self.sts.resource_version = self.next_version();
    }

    fn set_desired(&mut self, replicas: i32) {
        self.cr.spec.replicas = replicas;
        self.cr.metadata.generation = Some(self.cr.metadata.generation.unwrap_or(0) + 1);
        self.touch_cr();
    }

    /// The ordinal of a claim of the StatefulSet's pods, or `None` for other claims.
    fn ordinal(&self, claim: &str) -> Option<i32> {
        claim_ordinal(STS, &self.sts.claim_templates, claim)
    }
}

struct FakeKube(Mutex<State>);

impl FakeKube {
    fn new(replicas: i32, templates: &[&str]) -> Self {
        let mut cr = TideDBCluster::new(
            STS,
            TideDBClusterSpec {
                replicas,
                stateful_set: STS.into(),
            },
        );
        cr.metadata.generation = Some(1);
        let mut state = State {
            cr,
            sts: StatefulSetView {
                replicas,
                ready_replicas: 0,
                settled: true,
                selector: "app.kubernetes.io/name=tidedb".into(),
                resource_version: String::new(),
                claim_templates: templates.iter().map(|t| t.to_string()).collect(),
            },
            claims: BTreeMap::new(),
            events: Vec::new(),
            statuses: Vec::new(),
            version: 0,
            refused: Vec::new(),
            after_cluster_read: None,
            after_sts_read: None,
            fail_reads: None,
        };
        state.touch_cr();
        state.touch_sts();
        FakeKube(Mutex::new(state))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }
}

impl Kubernetes for FakeKube {
    async fn cluster(&self) -> anyhow::Result<TideDBCluster> {
        let mut s = self.state();
        if let Some(e) = &s.fail_reads {
            anyhow::bail!("{e}");
        }
        let cr = s.cr.clone();
        if let Some(mut hook) = s.after_cluster_read.take()
            && !hook(&mut s)
        {
            s.after_cluster_read = Some(hook);
        }
        Ok(cr)
    }

    async fn stateful_set(&self, name: &str) -> anyhow::Result<StatefulSetView> {
        assert_eq!(name, STS);
        let mut s = self.state();
        let sts = s.sts.clone();
        if let Some(mut hook) = s.after_sts_read.take()
            && !hook(&mut s)
        {
            s.after_sts_read = Some(hook);
        }
        Ok(sts)
    }

    async fn scale(&self, name: &str, replicas: i32, resource_version: &str) -> anyhow::Result<()> {
        assert_eq!(name, STS);
        let mut s = self.state();
        if s.sts.resource_version != resource_version {
            s.refused.push("scale");
            return Err(Conflict(format!("the StatefulSet {STS}")).into());
        }
        s.sts.replicas = replicas;
        s.touch_sts();
        Ok(())
    }

    async fn claims(&self, statefulset: &str, templates: &[String]) -> anyhow::Result<Vec<Claim>> {
        assert_eq!(statefulset, STS);
        Ok(self
            .state()
            .claims
            .iter()
            .filter_map(|(name, &terminating)| {
                Some(Claim {
                    name: name.clone(),
                    ordinal: claim_ordinal(STS, templates, name)?,
                    terminating,
                })
            })
            .collect())
    }

    async fn delete_claim(&self, name: &str) -> anyhow::Result<()> {
        // Kubernetes keeps a claim that a pod still uses; the harness removes it later.
        if let Some(terminating) = self.state().claims.get_mut(name) {
            *terminating = true;
        }
        Ok(())
    }

    async fn set_status(
        &self,
        status: &TideDBClusterStatus,
        resource_version: &str,
    ) -> anyhow::Result<String> {
        let mut s = self.state();
        if s.cr.metadata.resource_version.as_deref() != Some(resource_version) {
            s.refused.push("status");
            return Err(Conflict(format!("the TideDBCluster {STS}")).into());
        }
        s.cr.status = Some(status.clone());
        s.statuses.push(status.clone());
        s.touch_cr();
        Ok(s.cr.metadata.resource_version.clone().unwrap())
    }

    async fn event(&self, warning: bool, reason: &str, note: &str) {
        self.state()
            .events
            .push((warning, reason.to_string(), note.to_string()));
    }
}

// ---------------------------------------------------------------------------------------------
// Nodes: the operator's real HTTP client, reaching every pod on 127.0.0.1.

struct LocalNodes(HttpNodes);

impl Nodes for LocalNodes {
    async fn members(&self) -> anyhow::Result<ClusterStatus> {
        self.0.members().await
    }

    async fn decommission(&self, address: &str) -> anyhow::Result<String> {
        assert!(address.starts_with(&format!("{STS}-")), "{address}");
        let port = address.rsplit(':').next().unwrap();
        self.0.decommission(&format!("127.0.0.1:{port}")).await
    }
}

// ---------------------------------------------------------------------------------------------
// The harness: pods, volumes and the operator.

struct Pod {
    node: Option<RunningNode>,
    port: u16,
    id: String,
}

/// TLS and token settings shared by the nodes and the operator.
#[derive(Clone, Default)]
struct Security {
    tls: Option<(PathBuf, PathBuf, PathBuf)>,
    tokens: Option<PathBuf>,
    operator_token: Option<PathBuf>,
}

struct Harness {
    kube: Arc<FakeKube>,
    pods: Vec<Option<Pod>>,
    /// Data directories by ordinal (the volumes behind the claims).
    volumes: BTreeMap<i32, tempfile::TempDir>,
    /// Pods the test keeps down: the harness does not restart them.
    held: Vec<i32>,
    seed: String,
    security: Security,
    operator: Option<Reconciler<FakeKube, LocalNodes>>,
    retry_after: Duration,
    _dir: tempfile::TempDir,
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

impl Harness {
    async fn start(n: i32) -> Self {
        Self::start_with(n, Security::default(), tempfile::tempdir().unwrap()).await
    }

    async fn start_with(n: i32, security: Security, dir: tempfile::TempDir) -> Self {
        Self::build(n, &["data"], security, dir).await
    }

    /// A StatefulSet with these claim templates (the chart has one, `data`).
    async fn start_with_templates(n: i32, templates: &[&str]) -> Self {
        Self::build(
            n,
            templates,
            Security::default(),
            tempfile::tempdir().unwrap(),
        )
        .await
    }

    async fn build(n: i32, templates: &[&str], security: Security, dir: tempfile::TempDir) -> Self {
        let mut h = Harness {
            kube: Arc::new(FakeKube::new(n, templates)),
            pods: Vec::new(),
            volumes: BTreeMap::new(),
            held: Vec::new(),
            seed: String::new(),
            security,
            operator: None,
            retry_after: Duration::from_secs(1),
            _dir: dir,
        };
        h.sync().await;
        h.wait_converged().await;
        h.new_operator();
        h
    }

    fn scheme(&self) -> &'static str {
        if self.security.tls.is_some() {
            "https"
        } else {
            "http"
        }
    }

    /// Starts a new operator process (dropping the previous one and its open request).
    fn new_operator(&mut self) {
        self.operator = None;
        let base = format!("{}://127.0.0.1:{}", self.scheme(), self.pod(0).port);
        let ca = self.security.tls.as_ref().map(|(_, _, ca)| ca.clone());
        let nodes =
            HttpNodes::new(&base, ca.as_deref(), self.security.operator_token.clone()).unwrap();
        self.operator = Some(
            Reconciler::new(self.kube.clone(), Arc::new(LocalNodes(nodes)))
                .with_retry_after(self.retry_after),
        );
    }

    fn pod(&self, i: i32) -> &Pod {
        self.pods[i as usize].as_ref().unwrap()
    }

    fn node(&self, i: i32) -> Arc<tidedb_node::node::Node> {
        self.pod(i).node.as_ref().unwrap().node().unwrap()
    }

    async fn start_pod(&mut self, i: i32) -> Pod {
        let dir = self
            .volumes
            .entry(i)
            .or_insert_with(|| tempfile::tempdir().unwrap());
        {
            let mut s = self.kube.state();
            for t in s.sts.claim_templates.clone() {
                s.claims.entry(format!("{t}-{STS}-{i}")).or_insert(false);
            }
        }
        let port = free_port();
        let mut c = Config::with_data_dir(dir.path());
        c.listen = format!("127.0.0.1:{port}");
        c.peer_listen = "127.0.0.1:0".into();
        c.advertise_client = Some(format!("{STS}-{i}.{STS}-peer.test:{port}"));
        c.wal_sync = WalSync::Interval;
        c.unsafe_no_fsync = true;
        c.gossip_interval_ms = 50;
        c.failure_timeout_ms = 600;
        c.hint_interval_ms = 100;
        c.repair_interval_secs = 0;
        c.repair_pause_ms = 0;
        c.request_timeout_ms = 2_000;
        c.drain_timeout_ms = 1_000;
        c.memtable_bytes = 256 * 1024;
        if i > 0 {
            c.seeds = vec![self.seed.clone()];
        }
        if let Some((cert, key, ca)) = &self.security.tls {
            c.tls = TlsMode::All;
            c.tls_cert = Some(cert.clone());
            c.tls_key = Some(key.clone());
            c.tls_ca = Some(ca.clone());
        }
        c.auth_tokens = self.security.tokens.clone();
        let mut node = RunningNode::start(c, StartOptions::default())
            .await
            .unwrap();
        node.wait_started().await.unwrap();
        if i == 0 {
            self.seed = node.advertise.clone();
        }
        let id = node.node().unwrap().id.to_string();
        Pod {
            node: Some(node),
            port,
            id,
        }
    }

    /// Makes the pods match the fake StatefulSet, like its controller, and reports readiness.
    async fn sync(&mut self) {
        let replicas = self.kube.state().sts.replicas;
        while self.pods.len() > replicas as usize {
            if let Some(pod) = self.pods.pop().flatten()
                && let Some(node) = pod.node
            {
                node.shutdown().await.unwrap();
            }
        }
        // Claims whose deletion was requested go once no pod uses them, and a pod's volume with
        // its last claim.
        {
            let mut s = self.kube.state();
            let gone: Vec<String> = s
                .claims
                .iter()
                .filter(|&(name, &terminating)| {
                    terminating && s.ordinal(name).is_some_and(|o| o >= replicas)
                })
                .map(|(name, _)| name.clone())
                .collect();
            for name in gone {
                s.claims.remove(&name);
            }
            let kept: Vec<i32> = s.claims.keys().filter_map(|n| s.ordinal(n)).collect();
            self.volumes
                .retain(|&o, _| o < replicas || kept.contains(&o));
        }
        for i in 0..replicas {
            if self.pods.len() <= i as usize {
                self.pods.push(None);
            }
            let terminating = {
                let s = self.kube.state();
                s.claims
                    .iter()
                    .any(|(name, &t)| t && s.ordinal(name) == Some(i))
            };
            if self.pods[i as usize].is_none() && !terminating {
                let pod = self.start_pod(i).await;
                self.pods[i as usize] = Some(pod);
            } else if let Some(pod) = &self.pods[i as usize]
                && pod.node.is_none()
                && !self.held.contains(&i)
            {
                // A pod whose node was stopped by the test restarts with its volume.
                let pod = self.start_pod(i).await;
                self.pods[i as usize] = Some(pod);
            }
        }
        // A node that left asks its process to exit; on Kubernetes the pod restarts idle and
        // never becomes ready again.
        let ready = self
            .pods
            .iter()
            .flatten()
            .filter_map(|p| p.node.as_ref())
            .filter(|n| n.is_ready() && !n.shared().exit.is_cancelled())
            .count() as i32;
        let mut s = self.kube.state();
        if s.sts.ready_replicas != ready {
            // A status change is a change of the StatefulSet: its version moves on.
            s.sts.ready_replicas = ready;
            s.touch_sts();
        }
    }

    async fn wait_converged(&self) {
        let deadline = Instant::now() + DEADLINE;
        loop {
            let running: Vec<Arc<tidedb_node::node::Node>> = self
                .pods
                .iter()
                .flatten()
                .filter_map(|p| p.node.as_ref())
                .map(|n| n.node().unwrap())
                .collect();
            if running.iter().all(|n| {
                let view = n.membership.view();
                running.iter().all(|o| {
                    view.iter()
                        .any(|m| m.state.id == o.id && m.status_str() == "up")
                })
            }) {
                return;
            }
            assert!(Instant::now() < deadline, "the nodes did not converge");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Reconciles (every 50 ms instead of 2 s) and syncs the pods until `done`.
    async fn reconcile_until(&mut self, what: &str, mut done: impl FnMut(&Harness) -> bool) {
        let deadline = Instant::now() + DEADLINE;
        loop {
            if let Err(e) = self.operator.as_ref().unwrap().reconcile().await {
                panic!("reconcile failed: {e:#}");
            }
            self.sync().await;
            if done(self) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; status: {:?}; events: {:?}",
                self.status(),
                self.kube.state().events
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn set_desired(&self, replicas: i32) {
        self.kube.state().set_desired(replicas);
    }

    fn status(&self) -> TideDBClusterStatus {
        self.kube.state().cr.status.clone().unwrap_or_default()
    }

    fn stable_at(&self, replicas: i32) -> bool {
        let st = self.status();
        let s = self.kube.state();
        st.phase == Some(Phase::Stable)
            && s.sts.replicas == replicas
            && s.sts.ready_replicas == replicas
            && st.decommissioning.is_none()
    }

    fn reasons(&self) -> Vec<String> {
        self.kube
            .state()
            .events
            .iter()
            .map(|(_, r, _)| r.clone())
            .collect()
    }

    fn notes(&self, reason: &str) -> Vec<String> {
        self.kube
            .state()
            .events
            .iter()
            .filter(|(_, r, _)| r == reason)
            .map(|(_, _, n)| n.clone())
            .collect()
    }

    /// How node `observer` sees the node with `id`.
    fn seen_by(&self, observer: i32, id: &str) -> Option<String> {
        self.node(observer)
            .membership
            .view()
            .into_iter()
            .find(|m| m.state.id.to_string() == id)
            .map(|m| m.status_str().to_string())
    }

    /// The ordinals that still have a claim.
    fn claims(&self) -> Vec<i32> {
        let s = self.kube.state();
        let mut ordinals: Vec<i32> = s.claims.keys().filter_map(|n| s.ordinal(n)).collect();
        ordinals.sort();
        ordinals.dedup();
        ordinals
    }

    async fn write_keys(&self, keys: &[String]) {
        let node = self.node(0);
        for k in keys {
            node.write(
                k.as_bytes().to_vec(),
                Some(k.as_bytes().to_vec()),
                Consistency::All,
            )
            .await
            .unwrap();
        }
    }

    async fn assert_readable(&self, keys: &[String]) {
        let node = self.node(0);
        for k in keys {
            let record = node
                .read(k.as_bytes().to_vec(), Consistency::All)
                .await
                .unwrap();
            assert_eq!(
                record.and_then(|r| r.value).as_deref(),
                Some(k.as_bytes()),
                "{k}"
            );
        }
    }

    async fn shutdown(mut self) {
        self.operator = None;
        for pod in self.pods.drain(..).flatten() {
            if let Some(node) = pod.node {
                node.shutdown().await.unwrap();
            }
        }
    }
}

fn keys(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("key-{i}")).collect()
}

// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn scale_in_by_one() {
    let mut h = Harness::start(4).await;
    let keys = keys(300);
    h.write_keys(&keys).await;
    let leaving = h.pod(3).id.clone();
    h.set_desired(3);
    h.reconcile_until("3 stable replicas", |h| h.stable_at(3))
        .await;
    for o in 0..3 {
        assert_eq!(h.seen_by(o, &leaving).as_deref(), Some("left"), "node {o}");
    }
    assert_eq!(h.claims(), [0, 1, 2], "the claim of tidedb-3 is deleted");
    h.assert_readable(&keys).await;
    assert_eq!(
        h.reasons(),
        [
            "Decommissioning",
            "PodRemoved",
            "VolumeClaimDeleted",
            "Decommissioned"
        ]
    );
    let removed = &h.notes("PodRemoved")[0];
    assert!(
        removed.contains("tidedb-3 left the cluster") && removed.contains("records handed over"),
        "{removed}"
    );
    // The choice was recorded before the request was sent.
    let first = h.kube.state().statuses[0].clone();
    assert_eq!(first.decommissioning.as_ref().unwrap().pod, "tidedb-3");
    assert_eq!(first.decommissioning.as_ref().unwrap().node_id, leaving);
    h.shutdown().await;
}

#[tokio::test]
async fn scale_in_by_two() {
    let mut h = Harness::start(5).await;
    let keys = keys(300);
    h.write_keys(&keys).await;
    h.set_desired(3);
    let mut most_leaving = 0;
    h.reconcile_until("3 stable replicas", |h| {
        let leaving = h
            .node(0)
            .membership
            .view()
            .iter()
            .filter(|m| m.status_str() == "leaving")
            .count();
        most_leaving = most_leaving.max(leaving);
        h.stable_at(3)
    })
    .await;
    assert!(
        most_leaving <= 1,
        "{most_leaving} nodes were leaving at once"
    );
    let order: Vec<String> = h.notes("Decommissioning");
    assert_eq!(order.len(), 2, "{order:?}");
    assert!(
        order[0].contains("tidedb-4") && order[1].contains("tidedb-3"),
        "{order:?}"
    );
    assert_eq!(h.claims(), [0, 1, 2]);
    h.assert_readable(&keys).await;
    h.shutdown().await;
}

#[tokio::test]
async fn scale_out() {
    let mut h = Harness::start(3).await;
    h.reconcile_until("stable", |h| h.stable_at(3)).await;
    h.set_desired(4);
    h.reconcile_until("4 stable replicas", |h| h.stable_at(4))
        .await;
    let phases: Vec<Phase> = h
        .kube
        .state()
        .statuses
        .iter()
        .filter_map(|s| s.phase)
        .collect();
    let out = phases.iter().position(|p| *p == Phase::ScalingOut).unwrap();
    assert!(phases[out..].ends_with(&[Phase::Stable]), "{phases:?}");
    assert_eq!(
        h.notes("ScalingOut"),
        ["raised tidedb from 3 to 4 replicas"]
    );
    h.wait_converged().await;
    h.shutdown().await;
}

#[tokio::test]
async fn a_down_node_blocks_scale_in() {
    let mut h = Harness::start(4).await;
    let keys = keys(100);
    h.write_keys(&keys).await;
    // Node 1 goes down (its pod stays, not ready).
    let down = h.pod(1).id.clone();
    h.held.push(1);
    let node = h.pods[1].as_mut().unwrap().node.take().unwrap();
    node.shutdown().await.unwrap();
    let deadline = Instant::now() + DEADLINE;
    while h.seen_by(0, &down).as_deref() != Some("down") {
        assert!(Instant::now() < deadline, "node 1 is not seen as down");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    h.set_desired(3);
    for _ in 0..20 {
        h.operator.as_ref().unwrap().reconcile().await.unwrap();
        h.sync().await;
    }
    let st = h.status();
    assert_eq!(st.phase, Some(Phase::Waiting), "{st:?}");
    let message = st.message.unwrap();
    assert!(
        message.contains(&down[..8]) && message.contains("tidedb-1.") && message.contains("down"),
        "{message}"
    );
    assert!(st.decommissioning.is_none());
    assert!(!h.reasons().contains(&"Decommissioning".to_string()));
    assert_eq!(h.seen_by(0, &h.pod(3).id.clone()).as_deref(), Some("up"));
    // Node 1 comes back: the scale-in goes ahead.
    h.held.clear();
    h.reconcile_until("3 stable replicas", |h| h.stable_at(3))
        .await;
    h.assert_readable(&keys).await;
    h.shutdown().await;
}

/// Cuts tidedb-3 off from tidedb-0's peer port, so its hand-over to tidedb-0 fails.
fn cut_off_from_seed(h: &Harness) {
    let seed = h.seed.clone();
    h.node(3).transport.block(&seed);
}

#[tokio::test]
async fn a_failed_decommission_is_reported_and_retried() {
    let mut h = Harness::start(4).await;
    let keys = keys(200);
    h.write_keys(&keys).await;
    cut_off_from_seed(&h);
    h.set_desired(3);
    h.reconcile_until("a failed decommission", |h| {
        !h.notes("DecommissionFailed").is_empty()
    })
    .await;
    let failed = &h.notes("DecommissionFailed")[0];
    assert!(
        failed.contains("decommissioning tidedb-3 failed")
            && failed.contains("ranges could not be handed over"),
        "{failed}"
    );
    assert!(
        h.kube
            .state()
            .events
            .iter()
            .any(|(warning, r, _)| *warning && r == "DecommissionFailed")
    );
    let id = h.pod(3).id.clone();
    h.reconcile_until("the error in the status", |h| {
        h.status()
            .message
            .is_some_and(|m| m.contains("ranges could not be handed over"))
    })
    .await;
    assert_eq!(
        h.node(3).membership.me().status.as_str(),
        "up",
        "the node is up again"
    );
    h.node(3).transport.unblock_all();
    h.reconcile_until("3 stable replicas", |h| h.stable_at(3))
        .await;
    assert_eq!(h.seen_by(0, &id).as_deref(), Some("left"));
    h.assert_readable(&keys).await;
    h.shutdown().await;
}

#[tokio::test]
async fn raising_replicas_cancels_a_scale_in() {
    let mut h = Harness::start(4).await;
    cut_off_from_seed(&h);
    h.set_desired(3);
    h.reconcile_until("a failed decommission", |h| {
        !h.notes("DecommissionFailed").is_empty()
    })
    .await;
    h.set_desired(4);
    h.node(3).transport.unblock_all();
    h.reconcile_until("4 stable replicas", |h| h.stable_at(4))
        .await;
    assert_eq!(h.notes("ScaleInCancelled").len(), 1);
    assert!(!h.reasons().contains(&"PodRemoved".to_string()));
    assert_eq!(h.claims(), [0, 1, 2, 3]);
    let id = h.pod(3).id.clone();
    assert_eq!(h.seen_by(0, &id).as_deref(), Some("up"));
    h.shutdown().await;
}

#[tokio::test]
async fn an_operator_restarted_during_a_decommission_finishes_it() {
    let mut h = Harness::start(4).await;
    let keys = keys(300);
    h.write_keys(&keys).await;
    // A slow hand-over, so the node is still leaving when the operator goes away.
    h.node(3).transport.set_delay(Duration::from_millis(15));
    let id = h.pod(3).id.clone();
    h.set_desired(3);
    h.reconcile_until("tidedb-3 leaving", |h| {
        h.node(3).membership.me().status.as_str() == "leaving"
    })
    .await;
    // The operator stops; its open request is dropped. A new one starts.
    h.new_operator();
    assert_eq!(h.node(3).membership.me().status.as_str(), "leaving");
    h.reconcile_until("3 stable replicas", |h| h.stable_at(3))
        .await;
    for o in 0..3 {
        assert_eq!(h.seen_by(o, &id).as_deref(), Some("left"));
    }
    assert_eq!(h.claims(), [0, 1, 2]);
    h.assert_readable(&keys).await;
    h.shutdown().await;
}

#[tokio::test]
async fn claims_follow_the_statefulset_templates() {
    let mut h = Harness::start_with_templates(4, &["store", "logs"]).await;
    // A claim that matches no template (the chart's name, but not this StatefulSet's).
    h.kube.state().claims.insert(format!("data-{STS}-3"), false);
    h.set_desired(3);
    h.reconcile_until("3 stable replicas", |h| h.stable_at(3))
        .await;
    let names: Vec<String> = h.kube.state().claims.keys().cloned().collect();
    assert_eq!(
        names,
        [
            "data-tidedb-3",
            "logs-tidedb-0",
            "logs-tidedb-1",
            "logs-tidedb-2",
            "store-tidedb-0",
            "store-tidedb-1",
            "store-tidedb-2"
        ]
    );
    assert_eq!(
        h.notes("VolumeClaimDeleted"),
        [
            "deleted the volume claim logs-tidedb-3",
            "deleted the volume claim store-tidedb-3"
        ]
    );
    assert_eq!(
        h.reasons(),
        [
            "Decommissioning",
            "PodRemoved",
            "VolumeClaimDeleted",
            "VolumeClaimDeleted",
            "Decommissioned"
        ]
    );
    h.shutdown().await;
}

#[tokio::test]
async fn a_resource_changed_during_a_pass_is_not_acted_on() {
    let mut h = Harness::start(4).await;
    h.reconcile_until("4 stable replicas", |h| h.stable_at(4))
        .await;
    let written = h.kube.state().statuses.len();
    h.set_desired(3);
    // Someone raises spec.replicas back to 4 right after the operator read 3.
    h.kube.state().after_cluster_read = Some(Box::new(|s: &mut State| {
        s.set_desired(4);
        true
    }));
    let next = h.operator.as_ref().unwrap().reconcile().await.unwrap();
    assert_eq!(next, CONFLICT_REQUEUE, "a refused write is not an error");
    {
        let s = h.kube.state();
        assert_eq!(s.refused, ["status"], "the record of tidedb-3 was refused");
        assert_eq!(s.statuses.len(), written, "no status was written");
        assert!(s.cr.status.as_ref().unwrap().decommissioning.is_none());
        assert!(s.events.is_empty(), "{:?}", s.events);
    }
    // No decommission request was sent: node 3 stays up.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(h.node(3).membership.me().status.as_str(), "up");
    h.reconcile_until("4 stable replicas", |h| h.stable_at(4))
        .await;
    assert!(h.reasons().is_empty(), "{:?}", h.reasons());
    assert_eq!(h.node(3).membership.me().status.as_str(), "up");
    assert_eq!(h.kube.state().refused, ["status"]);
    h.shutdown().await;
}

#[tokio::test]
async fn a_statefulset_changed_during_a_pass_is_not_overwritten() {
    let mut h = Harness::start(4).await;
    let keys = keys(100);
    h.write_keys(&keys).await;
    // Once node 3 has left, someone scales the StatefulSet to 5 right after the operator read
    // it, before the operator lowers it to 3.
    let (node0, id) = (h.node(0), h.pod(3).id.clone());
    let fired = Arc::new(AtomicBool::new(false));
    let fired_in_hook = fired.clone();
    h.kube.state().after_sts_read = Some(Box::new(move |s: &mut State| {
        let left = node0
            .membership
            .view()
            .iter()
            .any(|m| m.state.id.to_string() == id && m.status_str() == "left");
        if left {
            s.sts.replicas = 5;
            s.touch_sts();
            fired_in_hook.store(true, Ordering::SeqCst);
        }
        left
    }));
    h.set_desired(3);
    let deadline = Instant::now() + DEADLINE;
    loop {
        h.operator.as_ref().unwrap().reconcile().await.unwrap();
        if fired.load(Ordering::SeqCst) {
            break;
        }
        h.sync().await;
        assert!(Instant::now() < deadline, "node 3 did not leave");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    {
        let s = h.kube.state();
        assert_eq!(s.sts.replicas, 5, "the other writer's replica count stays");
        assert_eq!(s.refused, ["scale"]);
    }
    assert!(!h.reasons().contains(&"PodRemoved".to_string()));
    assert_eq!(h.status().decommissioning.unwrap().pod, "tidedb-3");
    // The next pass sees 5 replicas and waits for a person.
    h.operator.as_ref().unwrap().reconcile().await.unwrap();
    let message = h.status().message.unwrap();
    assert!(message.contains("scale it back to 4"), "{message}");
    // The person scales it back; the operator finishes the scale-in.
    {
        let mut s = h.kube.state();
        s.sts.replicas = 4;
        s.touch_sts();
    }
    h.reconcile_until("3 stable replicas", |h| h.stable_at(3))
        .await;
    assert_eq!(h.claims(), [0, 1, 2]);
    h.assert_readable(&keys).await;
    h.shutdown().await;
}

// ---------------------------------------------------------------------------------------------
// TLS and tokens

fn write_private(path: &std::path::Path, content: &str) {
    use std::os::unix::fs::PermissionsExt;
    let tmp = path.with_extension("new");
    std::fs::write(&tmp, content).unwrap();
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}

/// A CA and one certificate for 127.0.0.1 and localhost, used by every node.
fn certificates(dir: &std::path::Path) -> (PathBuf, PathBuf, PathBuf) {
    use rcgen::{
        BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    };
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(ca_params, ca_key);
    let key = KeyPair::generate().unwrap();
    let mut params =
        CertificateParams::new(vec!["127.0.0.1".to_string(), "localhost".to_string()]).unwrap();
    params.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::ClientAuth,
    ];
    let cert = params.signed_by(&key, &issuer).unwrap();
    let paths = (
        dir.join("node.crt"),
        dir.join("node.key"),
        dir.join("ca.crt"),
    );
    std::fs::write(&paths.0, cert.pem()).unwrap();
    write_private(&paths.1, &key.serialize_pem());
    std::fs::write(&paths.2, ca_cert.pem()).unwrap();
    paths
}

#[tokio::test]
async fn operator_with_tls_and_a_rotated_token() {
    let dir = tempfile::tempdir().unwrap();
    let tls = certificates(dir.path());
    let tokens = dir.path().join("tokens");
    let line = |name: &str, token: &str| format!("{name} admin {}\n", hash_field(token));
    write_private(&tokens, &(line("old", "t-old") + &line("new", "t-new")));
    let operator_token = dir.path().join("operator.token");
    write_private(&operator_token, "t-old\n");
    let security = Security {
        tls: Some(tls),
        tokens: Some(tokens.clone()),
        operator_token: Some(operator_token.clone()),
    };
    let mut h = Harness::start_with(4, security, dir).await;
    let keys = keys(100);
    h.write_keys(&keys).await;
    h.set_desired(3);
    h.reconcile_until("3 stable replicas", |h| h.stable_at(3))
        .await;

    // Rotate: the nodes drop the old token, the operator's file gets the new one.
    write_private(&operator_token, "t-new\n");
    write_private(&tokens, &line("new", "t-new"));
    let old_token = h._dir.path().join("old.token");
    write_private(&old_token, "t-old\n");
    let ca = h.security.tls.as_ref().map(|t| t.2.clone());
    for i in 0..3 {
        let url = format!("https://127.0.0.1:{}", h.pod(i).port);
        let old = HttpNodes::new(&url, ca.as_deref(), Some(old_token.clone())).unwrap();
        let deadline = Instant::now() + DEADLINE;
        loop {
            match old.members().await {
                Err(e) if format!("{e:#}").contains("unauthorized (401)") => break,
                _ => {}
            }
            assert!(
                Instant::now() < deadline,
                "tidedb-{i} still accepts the old token"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    h.set_desired(2);
    h.reconcile_until("2 stable replicas", |h| h.stable_at(2))
        .await;
    assert_eq!(h.notes("Decommissioned").len(), 2);
    h.assert_readable(&keys).await;
    h.shutdown().await;
}

// ---------------------------------------------------------------------------------------------
// Health endpoints

/// Nodes that cannot be reached: the operator reports it in the status and carries on.
struct NoNodes;

impl Nodes for NoNodes {
    async fn members(&self) -> anyhow::Result<ClusterStatus> {
        anyhow::bail!("no nodes in this test")
    }

    async fn decommission(&self, _address: &str) -> anyhow::Result<String> {
        anyhow::bail!("no nodes in this test")
    }
}

/// Nodes that never answer, so every pass hangs.
struct HangingNodes;

impl Nodes for HangingNodes {
    async fn members(&self) -> anyhow::Result<ClusterStatus> {
        std::future::pending().await
    }

    async fn decommission(&self, _address: &str) -> anyhow::Result<String> {
        std::future::pending().await
    }
}

async fn serve_health(health: Arc<Health>) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(health::serve(listener, health));
    addr
}

/// `GET path` over plain HTTP/1.1: the status code and the body.
async fn get(addr: SocketAddr, path: &str) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: operator\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    let code = response.split(' ').nth(1).unwrap().parse().unwrap();
    let body = response.split_once("\r\n\r\n").unwrap().1.to_string();
    (code, body)
}

#[tokio::test]
async fn readiness_follows_the_last_pass() {
    let kube = Arc::new(FakeKube::new(3, &["data"]));
    let health = Arc::new(Health::new(health::STUCK_AFTER));
    let addr = serve_health(health.clone()).await;
    let operator = Reconciler::new(kube.clone(), Arc::new(NoNodes)).with_health(health);
    assert_eq!(
        get(addr, "/health/ready").await,
        (503, "no reconcile pass has finished yet\n".into())
    );
    assert_eq!(get(addr, "/health/live").await, (200, "live\n".into()));
    operator.reconcile().await.unwrap();
    assert_eq!(get(addr, "/health/ready").await, (200, "ready\n".into()));
    // The resource cannot be read (deleted, or the operator lost its rights).
    kube.state().fail_reads = Some("tidedbclusters \"tidedb\" not found".into());
    operator.reconcile().await.unwrap_err();
    let (code, body) = get(addr, "/health/ready").await;
    assert_eq!(code, 503, "{body}");
    assert_eq!(
        body,
        "the last reconcile pass failed: tidedbclusters \"tidedb\" not found\n"
    );
    assert_eq!(get(addr, "/health/live").await, (200, "live\n".into()));
    kube.state().fail_reads = None;
    operator.reconcile().await.unwrap();
    assert_eq!(get(addr, "/health/ready").await, (200, "ready\n".into()));
    assert_eq!(get(addr, "/health/live").await, (200, "live\n".into()));
}

#[tokio::test]
async fn a_stuck_pass_fails_liveness() {
    let kube = Arc::new(FakeKube::new(3, &["data"]));
    let health = Arc::new(Health::new(Duration::from_millis(300)));
    let addr = serve_health(health.clone()).await;
    let operator =
        Arc::new(Reconciler::new(kube, Arc::new(HangingNodes)).with_health(health.clone()));
    let pass = tokio::spawn({
        let operator = operator.clone();
        async move { operator.reconcile().await }
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let body = loop {
        let (code, body) = get(addr, "/health/live").await;
        if code == 503 {
            break body;
        }
        assert_eq!(code, 200);
        assert!(Instant::now() < deadline, "live never turned 503");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(
        body.starts_with("a reconcile pass has been running for") && body.contains("(limit 0 s)"),
        "{body}"
    );
    // The pass ends (here: its task is stopped): live again.
    pass.abort();
    assert!(pass.await.unwrap_err().is_cancelled());
    assert_eq!(get(addr, "/health/live").await, (200, "live\n".into()));
}
