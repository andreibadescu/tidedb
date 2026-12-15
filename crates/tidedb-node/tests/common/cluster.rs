//! An in-process test cluster: N nodes in one test process, each with its own data
//! directory and ports, that can be crashed, restarted and cut off from each other.

use std::sync::Arc;
use std::time::Duration;

use tidedb_node::config::Config;
use tidedb_node::node::Node;
use tidedb_node::{RunningNode, StartOptions};
use tidedb_types::Clock;
use uuid::Uuid;

use super::{Client, eventually, test_config};

/// Set `TIDEDB_TEST_LOG=debug` (or any filter) to see node logs while debugging a test.
pub fn init_test_logging() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if let Ok(filter) = std::env::var("TIDEDB_TEST_LOG") {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
                .with_test_writer()
                .try_init();
        }
    });
}

pub struct TestCluster {
    pub nodes: Vec<Option<RunningNode>>,
    pub configs: Vec<Config>,
    pub dirs: Vec<tempfile::TempDir>,
    pub ids: Vec<Uuid>,
    /// Optional per-node wall clocks (to simulate clock skew).
    pub clocks: Vec<Option<Arc<dyn Clock>>>,
}

impl TestCluster {
    pub async fn start(n: usize) -> Self {
        Self::start_with(n, |_, _| {}).await
    }

    /// Starts `n` nodes; `tweak(i, config)` can change each node's configuration.
    pub async fn start_with(n: usize, tweak: impl Fn(usize, &mut Config)) -> Self {
        Self::start_with_clocks(n, tweak, |_| None).await
    }

    /// Like [`TestCluster::start_with`], with an optional wall clock per node.
    pub async fn start_with_clocks(
        n: usize,
        tweak: impl Fn(usize, &mut Config),
        clock: impl Fn(usize) -> Option<Arc<dyn Clock>>,
    ) -> Self {
        init_test_logging();
        let mut c = TestCluster {
            nodes: Vec::new(),
            configs: Vec::new(),
            dirs: Vec::new(),
            ids: Vec::new(),
            clocks: Vec::new(),
        };
        for i in 0..n {
            c.clocks.push(clock(i));
            c.add_node_with(|cfg| tweak(i, cfg)).await;
        }
        assert!(
            c.wait_converged(Duration::from_secs(10)).await,
            "cluster of {n} did not converge"
        );
        c
    }

    /// The seed address (node 0's peer address).
    pub fn seed(&self) -> String {
        self.configs[0].peer_listen.clone()
    }

    /// A configuration for a new node that would join this cluster.
    pub fn new_config(&mut self) -> Config {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = test_config(dir.path());
        if !self.configs.is_empty() {
            cfg.seeds = vec![self.seed()];
        }
        self.dirs.push(dir);
        cfg
    }

    /// Adds and starts a node that joins through node 0. Returns its index.
    pub async fn add_node_with(&mut self, tweak: impl FnOnce(&mut Config)) -> usize {
        let mut cfg = self.new_config();
        tweak(&mut cfg);
        if self.clocks.len() <= self.configs.len() {
            self.clocks.push(None);
        }
        let opts = StartOptions {
            clock: self.clocks[self.configs.len()].clone(),
            ..Default::default()
        };
        let mut node = RunningNode::start(cfg.clone(), opts).await.unwrap();
        node.wait_started().await.unwrap();
        // Pin the bound ports so a restart comes back on the same addresses.
        cfg.listen = node.client_addr.to_string();
        cfg.peer_listen = node.peer_addr.to_string();
        if self.configs.is_empty() {
            cfg.seeds = vec![cfg.peer_listen.clone()];
        }
        self.ids.push(node.node_id);
        self.configs.push(cfg);
        self.nodes.push(Some(node));
        self.nodes.len() - 1
    }

    pub async fn add_node(&mut self) -> usize {
        self.add_node_with(|_| {}).await
    }

    pub fn running(&self) -> impl Iterator<Item = (usize, &RunningNode)> {
        self.nodes
            .iter()
            .enumerate()
            .filter_map(|(i, n)| n.as_ref().map(|n| (i, n)))
    }

    pub fn node(&self, i: usize) -> Arc<Node> {
        self.nodes[i]
            .as_ref()
            .expect("node is running")
            .node()
            .expect("node has started")
    }

    pub fn client(&self, i: usize) -> Client {
        Client::new(&self.configs[i].listen)
    }

    pub fn id(&self, i: usize) -> Uuid {
        self.ids[i]
    }

    pub fn index_of(&self, id: Uuid) -> usize {
        self.ids.iter().position(|x| *x == id).expect("known node")
    }

    /// The value node `i` holds locally for `key` (no coordination), `None` if absent or deleted.
    pub fn local_value(&self, i: usize, key: &str) -> Option<Vec<u8>> {
        self.node(i).storage.get_value(key.as_bytes()).unwrap()
    }

    /// The newest local record node `i` holds for `key`, including tombstones.
    pub fn local_record(&self, i: usize, key: &str) -> Option<tidedb_types::Record> {
        self.node(i).storage.get(key.as_bytes()).unwrap()
    }

    /// Indices of the replicas of `key`, primary first.
    pub fn replicas_of(&self, key: &str) -> Vec<usize> {
        let (_, any) = self.running().next().expect("a running node");
        let node = any.node().unwrap();
        node.placement(key.as_bytes())
            .replicas
            .into_iter()
            .map(|id| self.index_of(id))
            .collect()
    }

    /// Kills node `i` without any cleanup, like `kill -9`.
    pub async fn crash(&mut self, i: usize) {
        self.nodes[i].take().expect("node is running").crash().await;
    }

    /// Stops node `i` gracefully.
    pub async fn stop(&mut self, i: usize) {
        self.nodes[i]
            .take()
            .expect("node is running")
            .shutdown()
            .await
            .unwrap();
    }

    pub async fn restart(&mut self, i: usize) {
        self.restart_with(i, |_| {}).await
    }

    /// Starts node `i` again from its data directory, with an optional config change.
    pub async fn restart_with(&mut self, i: usize, f: impl FnOnce(&mut Config)) {
        assert!(self.nodes[i].is_none(), "node {i} is still running");
        f(&mut self.configs[i]);
        let opts = StartOptions {
            clock: self.clocks[i].clone(),
            ..Default::default()
        };
        let mut node = RunningNode::start(self.configs[i].clone(), opts)
            .await
            .unwrap();
        node.wait_started().await.unwrap();
        self.configs[i].listen = node.client_addr.to_string();
        self.configs[i].peer_listen = node.peer_addr.to_string();
        self.nodes[i] = Some(node);
    }

    /// Cuts node `i` off from every other node, in both directions.
    pub fn partition(&self, i: usize) {
        let target = self.configs[i].peer_listen.clone();
        for (j, n) in self.running() {
            let node = n.node().unwrap();
            if j == i {
                for (k, cfg) in self.configs.iter().enumerate() {
                    if k != i {
                        node.transport.block(&cfg.peer_listen);
                    }
                }
            } else {
                node.transport.block(&target);
            }
        }
    }

    /// Slows every other node's calls to node `i` by `delay`; node `i` itself stays fast, so
    /// its heartbeats keep arriving and it is not seen as down.
    pub fn slow_link_to(&self, i: usize, delay: Duration) {
        let target = self.configs[i].peer_listen.clone();
        for (j, n) in self.running() {
            if j != i {
                n.node().unwrap().transport.set_delay_to(&target, delay);
            }
        }
    }

    pub fn heal(&self) {
        for (_, n) in self.running() {
            n.node().unwrap().transport.unblock_all();
        }
    }

    /// How node `observer` sees node `subject` (`up`, `down`, ...), if it knows it at all.
    pub fn status_seen_by(&self, observer: usize, subject: usize) -> Option<String> {
        let node = self.node(observer);
        node.membership
            .get(self.ids[subject])
            .map(|m| m.status_str().to_string())
    }

    /// True once every running node sees every running node as up.
    pub fn converged(&self) -> bool {
        let running: Vec<usize> = self.running().map(|(i, _)| i).collect();
        running.iter().all(|&o| {
            running
                .iter()
                .all(|&s| self.status_seen_by(o, s).as_deref() == Some("up"))
        })
    }

    pub async fn wait_converged(&self, timeout: Duration) -> bool {
        eventually(timeout, || async { self.converged() }).await
    }

    pub async fn shutdown(mut self) {
        for i in 0..self.nodes.len() {
            if let Some(n) = self.nodes[i].take() {
                n.shutdown().await.unwrap();
            }
        }
    }
}
