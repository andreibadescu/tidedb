//! The operator against real in-process TideDB nodes and an in-memory Kubernetes API.
//!
//! The fake StatefulSet behaves like the real one: lowering its replica count stops the
//! highest nodes ("pods"), raising it starts new ones, and each pod keeps its data directory
//! (its "volume claim") until the operator deletes the claim. Pods advertise
//! `tidedb-<n>.tidedb-peer.test:<port>`, as on Kubernetes, and every node listens on 127.0.0.1.

use std::collections::BTreeMap;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tidedb_node::auth::hash_field;
use tidedb_node::config::{TlsMode, WalSync};
use tidedb_node::{Config, RunningNode, StartOptions};
use tidedb_operator::crd::{Phase, TideDBCluster, TideDBClusterSpec, TideDBClusterStatus};
use tidedb_operator::nodes::HttpNodes;
use tidedb_operator::plan::{Claim, StatefulSetView};
use tidedb_operator::reconcile::{Kubernetes, Nodes, Reconciler};
use tidedb_types::Consistency;
use tidedb_types::api::ClusterStatus;
use tokio::time::Instant;

const STS: &str = "tidedb";
const DEADLINE: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------------------------
// In-memory Kubernetes

struct State {
    cr: TideDBCluster,
    sts: StatefulSetView,
    /// Volume claims by ordinal; `true` once deletion was requested.
    claims: BTreeMap<i32, bool>,
    events: Vec<(bool, String, String)>,
    statuses: Vec<TideDBClusterStatus>,
}

struct FakeKube(Mutex<State>);

impl FakeKube {
    fn new(replicas: i32) -> Self {
        let mut cr = TideDBCluster::new(
            STS,
            TideDBClusterSpec {
                replicas,
                stateful_set: STS.into(),
            },
        );
        cr.metadata.generation = Some(1);
        FakeKube(Mutex::new(State {
            cr,
            sts: StatefulSetView {
                replicas,
                ready_replicas: 0,
                settled: true,
                selector: "app.kubernetes.io/name=tidedb".into(),
            },
            claims: BTreeMap::new(),
            events: Vec::new(),
            statuses: Vec::new(),
        }))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }
}

impl Kubernetes for FakeKube {
    async fn cluster(&self) -> anyhow::Result<TideDBCluster> {
        Ok(self.state().cr.clone())
    }

    async fn stateful_set(&self, name: &str) -> anyhow::Result<StatefulSetView> {
        assert_eq!(name, STS);
        Ok(self.state().sts.clone())
    }

    async fn scale(&self, name: &str, replicas: i32) -> anyhow::Result<()> {
        assert_eq!(name, STS);
        self.state().sts.replicas = replicas;
        Ok(())
    }

    async fn claims(&self, statefulset: &str) -> anyhow::Result<Vec<Claim>> {
        assert_eq!(statefulset, STS);
        Ok(self
            .state()
            .claims
            .iter()
            .map(|(&ordinal, &terminating)| Claim {
                name: format!("data-{STS}-{ordinal}"),
                ordinal,
                terminating,
            })
            .collect())
    }

    async fn delete_claim(&self, name: &str) -> anyhow::Result<()> {
        let ordinal: i32 = name
            .strip_prefix(&format!("data-{STS}-"))
            .unwrap()
            .parse()
            .unwrap();
        // Kubernetes keeps a claim that a pod still uses; the harness removes it later.
        if let Some(terminating) = self.state().claims.get_mut(&ordinal) {
            *terminating = true;
        }
        Ok(())
    }

    async fn set_status(&self, status: &TideDBClusterStatus) -> anyhow::Result<()> {
        let mut s = self.state();
        s.cr.status = Some(status.clone());
        s.statuses.push(status.clone());
        Ok(())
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
        let mut h = Harness {
            kube: Arc::new(FakeKube::new(n)),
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
        self.kube.state().claims.entry(i).or_insert(false);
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
        // Claims whose deletion was requested go once no pod uses them.
        let gone: Vec<i32> = self
            .kube
            .state()
            .claims
            .iter()
            .filter(|&(&o, &terminating)| terminating && o >= replicas)
            .map(|(&o, _)| o)
            .collect();
        for o in gone {
            self.kube.state().claims.remove(&o);
            self.volumes.remove(&o);
        }
        for i in 0..replicas {
            if self.pods.len() <= i as usize {
                self.pods.push(None);
            }
            let terminating = self.kube.state().claims.get(&i) == Some(&true);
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
        self.kube.state().sts.ready_replicas = ready;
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
        let mut s = self.kube.state();
        s.cr.spec.replicas = replicas;
        s.cr.metadata.generation = Some(s.cr.metadata.generation.unwrap_or(0) + 1);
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

    fn claims(&self) -> Vec<i32> {
        self.kube.state().claims.keys().copied().collect()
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
