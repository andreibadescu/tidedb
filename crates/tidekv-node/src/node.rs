//! A running node: storage, clock and the request paths.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tidekv_storage::Engine;
use tidekv_types::api::{ClusterStatus, MemberStatus};
use tidekv_types::{Consistency, Hlc, Record, Timestamp};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::config::Config;
use crate::error::RequestError;
use crate::identity::Identity;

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
    identity: Mutex<Identity>,
    /// Cancelled when the node stops; background loops watch it.
    pub(crate) stop: CancellationToken,
    pub(crate) tasks: Mutex<JoinSet<()>>,
    /// Startup warnings an operator should see (also logged).
    pub warnings: Mutex<Vec<String>>,
}

pub(crate) struct NodeParts {
    pub config: Config,
    pub identity: Identity,
    pub client_addr: String,
    pub peer_addr: String,
    pub hlc: Hlc,
    pub storage: Arc<Engine>,
}

impl Node {
    pub(crate) fn new(parts: NodeParts) -> Arc<Self> {
        Arc::new(Node {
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
            warnings: Mutex::new(Vec::new()),
        })
    }

    pub fn identity(&self) -> Identity {
        self.identity.lock().unwrap().clone()
    }

    /// Updates and saves the identity file.
    pub(crate) fn update_identity(&self, f: impl FnOnce(&mut Identity)) {
        let mut id = self.identity.lock().unwrap();
        f(&mut id);
        if let Err(e) = id.save(&self.data_dir) {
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

    /// Writes a value (`Some`) or a tombstone (`None`).
    pub async fn write(
        &self,
        key: Vec<u8>,
        value: Option<Vec<u8>>,
        _cl: Consistency,
    ) -> Result<WriteOutcome, RequestError> {
        let ts = self.hlc.now();
        let record = Record { key, ts, value };
        record.validate()?;
        self.local_put(vec![record]).await?;
        Ok(WriteOutcome { ts, acks: 1 })
    }

    /// Reads the newest version of a key.
    pub async fn read(
        &self,
        key: Vec<u8>,
        _cl: Consistency,
    ) -> Result<Option<Record>, RequestError> {
        self.local_get(key).await
    }

    pub fn cluster_status(&self) -> ClusterStatus {
        let id = self.identity();
        ClusterStatus {
            cluster_name: self.config.cluster_name.clone(),
            replication_factor: self.config.replication_factor,
            vnodes: self.config.vnodes,
            node_id: self.id.to_string(),
            members: vec![MemberStatus {
                node_id: self.id.to_string(),
                address: self.client_addr.clone(),
                peer_address: self.peer_addr.clone(),
                status: "up".into(),
                generation: id.generation,
                positions: self.config.vnodes,
                ring_share: 100.0,
            }],
        }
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
