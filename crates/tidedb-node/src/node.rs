//! A running node: storage, clock and the request paths.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tidedb_storage::Engine;
use tidedb_types::api::{ClusterStatus, MemberStatus};
use tidedb_types::{Hlc, Record, Timestamp};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::config::Config;
use crate::error::RequestError;
use crate::hints::HintStore;
use crate::identity::Identity;
use crate::membership::{MemberState, Membership, RingChange, Status};
use crate::metrics::{Exposition, Metrics};
use crate::ring::{Location, tokens_for};
use crate::transport::Transport;

/// Result of a successful write.
#[derive(Debug, Clone, Copy)]
pub struct WriteOutcome {
    pub ts: Timestamp,
    pub acks: usize,
}

pub struct Node {
    pub config: Config,
    pub id: Uuid,
    pub data_dir: PathBuf,
    /// Advertised client API address.
    pub client_addr: String,
    /// Advertised peer API address.
    pub peer_addr: String,
    pub hlc: Hlc,
    pub storage: Arc<Engine>,
    pub membership: Arc<Membership>,
    pub transport: Arc<Transport>,
    pub hints: HintStore,
    pub metrics: Arc<Metrics>,
    /// Serializes repair, cleanup and data transfers.
    pub(crate) repair_lock: tokio::sync::Mutex<()>,
    identity: Mutex<Identity>,
    exit: CancellationToken,
    /// Cancelled when the node stops; background loops watch it.
    pub(crate) stop: CancellationToken,
    pub(crate) tasks: Mutex<JoinSet<()>>,
    /// The decommission in progress, if any. Requests wait on it instead of running it, so it
    /// finishes even if the client that started it disconnects.
    pub(crate) decommission_run: Mutex<Option<crate::topology::DecommissionRun>>,
    /// Startup warnings an operator should see (also logged).
    pub warnings: Mutex<Vec<String>>,
    /// What `members.json` last held, so it is written only when the members change.
    pub(crate) members_saved: Mutex<crate::known_members::Fingerprint>,
    /// Limits the warning about 0.2 nodes to one a minute.
    pub(crate) old_peer_warning: crate::gossip::Throttle,
}

pub(crate) struct NodeParts {
    pub config: Config,
    pub identity: Identity,
    pub client_addr: String,
    pub peer_addr: String,
    pub hlc: Hlc,
    pub storage: Arc<Engine>,
    pub exit: CancellationToken,
    pub transport: Arc<Transport>,
    pub metrics: Arc<Metrics>,
}

impl Node {
    pub(crate) fn new(parts: NodeParts) -> std::io::Result<Arc<Self>> {
        let id = &parts.identity;
        let me = MemberState {
            id: id.node_id,
            peer_addr: parts.peer_addr.clone(),
            client_addr: parts.client_addr.clone(),
            generation: id.generation,
            version: 0,
            status: if id.bootstrapped {
                Status::Up
            } else {
                Status::Joining
            },
            tokens: tokens_for(id.node_id, parts.config.vnodes),
            left_at_ms: 0,
            location: Location::new(id.region.clone(), id.zone.clone()),
        };
        let membership = Membership::new(
            me,
            parts.config.replication_factor.clone(),
            parts.config.failure_timeout(),
            Duration::from_secs(parts.config.left_retention_secs),
        );
        let hints = HintStore::open(
            &parts.config.data_dir.join("hints"),
            parts.config.max_hint_bytes,
            parts.config.max_hint_window_secs * 1000,
        )?;
        Ok(Arc::new(Node {
            membership: Arc::new(membership),
            hints,
            metrics: parts.metrics,
            repair_lock: tokio::sync::Mutex::new(()),
            transport: parts.transport,
            exit: parts.exit,
            id: parts.identity.node_id,
            data_dir: parts.config.data_dir.clone(),
            config: parts.config,
            client_addr: parts.client_addr,
            peer_addr: parts.peer_addr,
            hlc: parts.hlc,
            storage: parts.storage,
            identity: Mutex::new(parts.identity),
            stop: CancellationToken::new(),
            tasks: Mutex::new(JoinSet::new()),
            decommission_run: Mutex::new(None),
            warnings: Mutex::new(Vec::new()),
            members_saved: Mutex::new(Vec::new()),
            old_peer_warning: crate::gossip::Throttle::new(Duration::from_secs(60)),
        }))
    }

    pub fn identity(&self) -> Identity {
        self.identity.lock().unwrap().clone()
    }

    /// Updates and saves the identity file.
    pub(crate) fn update_identity(&self, f: impl FnOnce(&mut Identity)) {
        let mut id = self.identity.lock().unwrap();
        f(&mut id);
        if let Err(e) = id.save(&self.data_dir, !self.config.unsafe_no_fsync) {
            tracing::warn!(error = %e, "cannot save node identity");
        }
    }

    /// Spawns a background loop that stops when the node stops.
    pub(crate) fn spawn_loop<F>(
        self: &Arc<Self>,
        name: &'static str,
        f: impl FnOnce(Arc<Node>) -> F,
    ) where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        use tracing::Instrument;
        let stop = self.stop.clone();
        let fut = f(self.clone());
        self.tasks.lock().unwrap().spawn(
            async move {
                tokio::select! {
                    _ = stop.cancelled() => {}
                    _ = fut => {}
                }
            }
            .instrument(tracing::info_span!("loop", name)),
        );
    }

    pub(crate) fn start_background(self: &Arc<Self>) {
        self.start_repair_loop();
        self.spawn_loop("hints", |node| async move {
            loop {
                tokio::time::sleep(node.config.hint_interval()).await;
                node.deliver_hints().await;
            }
        });
        self.spawn_loop("identity", |node| async move {
            loop {
                tokio::time::sleep(Duration::from_secs(10)).await;
                let now = node.hlc.wall_ms();
                node.update_identity(|id| id.last_seen_ms = now);
            }
        });
    }

    /// Warns if the node was down longer than the tombstone grace period: it may hold data
    /// that was deleted elsewhere while it was away, and repair could bring it back.
    pub(crate) fn check_downtime(&self, previous_last_seen_ms: u64) {
        let down_ms = self.hlc.wall_ms().saturating_sub(previous_last_seen_ms);
        let grace_ms = self.config.gc_grace_secs * 1000;
        if down_ms > grace_ms {
            let msg = format!(
                "this node was down for {}s, longer than the tombstone grace period ({}s); it may bring deleted data back. Wipe its data directory and rejoin (see docs/operations.md)",
                down_ms / 1000,
                self.config.gc_grace_secs
            );
            tracing::warn!("{msg}");
            self.warnings.lock().unwrap().push(msg);
        }
    }

    /// Stores a record in the local storage engine.
    pub async fn local_put(&self, records: Vec<Record>) -> Result<(), RequestError> {
        let storage = self.storage.clone();
        tokio::task::spawn_blocking(move || storage.put_batch(records))
            .await
            .map_err(|e| RequestError::Internal(e.to_string()))?
            .map_err(RequestError::from)
    }

    /// Reads the newest local version of a key (possibly a tombstone).
    pub async fn local_get(&self, key: Vec<u8>) -> Result<Option<Record>, RequestError> {
        let storage = self.storage.clone();
        tokio::task::spawn_blocking(move || storage.get(&key))
            .await
            .map_err(|e| RequestError::Internal(e.to_string()))?
            .map_err(RequestError::from)
    }

    pub fn cluster_status(&self) -> ClusterStatus {
        let shares = self.membership.current_ring().primary_shares();
        ClusterStatus {
            cluster_name: self.config.cluster_name.clone(),
            replication_factor: self.config.replication_factor.max_copies(),
            replication: self.config.replication_factor.to_string(),
            vnodes: self.config.vnodes,
            node_id: self.id.to_string(),
            members: self
                .membership
                .view()
                .into_iter()
                .map(|m| MemberStatus {
                    node_id: m.state.id.to_string(),
                    address: m.state.client_addr.clone(),
                    peer_address: m.state.peer_addr.clone(),
                    zone: m.state.location.zone.clone(),
                    region: m.state.location.region.clone(),
                    status: m.status_str().into(),
                    generation: m.state.generation,
                    positions: m.state.tokens.len(),
                    ring_share: shares.get(&m.state.id).copied().unwrap_or(0.0),
                })
                .collect(),
        }
    }

    /// Writes the gauges that are computed at scrape time: membership, ring share, hints and storage.
    pub fn render_metrics(&self, out: &mut Exposition) {
        let view = self.membership.view();
        out.family(
            "tidedb_cluster_members",
            "gauge",
            "Cluster members by status, as seen by this node.",
        );
        for status in ["up", "down", "joining", "leaving", "left"] {
            let n = view.iter().filter(|m| m.status_str() == status).count();
            out.sample("tidedb_cluster_members", &[("status", status)], n as f64);
        }
        let share = self
            .membership
            .current_ring()
            .primary_shares()
            .get(&self.id)
            .copied()
            .unwrap_or(0.0);
        out.gauge(
            "tidedb_ring_share_ratio",
            "Share of the hash ring this node is primary for (0 to 1).",
            share / 100.0,
        );
        let pending: usize = self
            .hints
            .targets()
            .into_iter()
            .map(|t| self.hints.pending(t))
            .sum();
        out.gauge(
            "tidedb_hints_pending",
            "Hints stored on this node waiting for delivery.",
            pending as f64,
        );
        let s = self.storage.stats();
        out.gauge(
            "tidedb_storage_sstables",
            "Live SSTables.",
            s.sstables as f64,
        );
        out.gauge(
            "tidedb_storage_memtable_bytes",
            "Approximate bytes in the active memtable.",
            s.memtable_bytes as f64,
        );
        out.gauge(
            "tidedb_storage_disk_bytes",
            "Total size of the live SSTables.",
            s.disk_bytes as f64,
        );
        let counters: [(&str, &str, u64); 5] = [
            (
                "tidedb_storage_flushes_total",
                "Memtable flushes to SSTables.",
                s.flushes,
            ),
            (
                "tidedb_storage_compactions_total",
                "SSTable compactions.",
                s.compactions,
            ),
            (
                "tidedb_storage_bloom_skips_total",
                "SSTable lookups skipped thanks to bloom filters.",
                s.bloom_skips,
            ),
            (
                "tidedb_storage_sstable_reads_total",
                "SSTable lookups that read a data block.",
                s.sstable_reads,
            ),
            (
                "tidedb_storage_tombstones_purged_total",
                "Tombstones purged by compaction after the grace period.",
                s.tombstones_purged,
            ),
        ];
        for (name, help, v) in counters {
            out.family(name, "counter", help);
            out.sample(name, &[], v as f64);
        }
    }

    /// Asks the process to exit (after this node left the cluster).
    pub(crate) fn request_exit(&self) {
        self.exit.cancel();
    }

    /// Reacts to a ring change: fetch the data of any range this node just gained.
    pub(crate) fn after_ring_change(self: &Arc<Self>, change: RingChange) {
        if !change.new.contains(self.id) {
            return;
        }
        let arcs = crate::ring::Ring::gained_arcs(&change.old, &change.new, self.id);
        if arcs.iter().all(|(_, sources)| sources.is_empty()) {
            return;
        }
        let node = self.clone();
        self.spawn_loop("repair-gained", |_| async move {
            node.repair_gained(arcs).await;
        });
    }

    /// Stops background loops and closes storage cleanly.
    pub(crate) async fn stop(&self) {
        self.stop.cancel();
        let mut tasks = std::mem::take(&mut *self.tasks.lock().unwrap());
        if tokio::time::timeout(Duration::from_secs(5), async {
            while tasks.join_next().await.is_some() {}
        })
        .await
        .is_err()
        {
            tasks.abort_all();
        }
        let storage = self.storage.clone();
        match tokio::task::spawn_blocking(move || storage.close()).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::error!(error = %e, "closing storage failed"),
            Err(e) => tracing::error!(error = %e, "closing storage panicked"),
        }
        let now = self.hlc.wall_ms();
        self.update_identity(|id| id.last_seen_ms = now);
    }

    /// Simulates a crash: stops background loops without flushing anything.
    pub(crate) fn abort(&self) {
        self.stop.cancel();
        self.tasks.lock().unwrap().abort_all();
    }
}
