//! Node snapshots and loading records: the node's part of backups and restore.
//!
//! A snapshot is a copy of this node's data at one moment, taken by the storage engine with a
//! flush and hard links (see [`tidedb_storage::Engine::snapshot`]), kept in
//! `<data-dir>/snapshots/<name>/` until it is deleted. `tidedb cluster snapshot` takes one on
//! every node and copies the files off the nodes. Loading is the way back in: records keep the
//! timestamps they had in the backed-up cluster, so the newest version of each key still wins.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tidedb_types::api::{SnapshotFileInfo, SnapshotInfo, valid_snapshot_name};
use tidedb_types::{Clock, Consistency, Record, SystemClock};
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::coordinator::Placement;
use crate::error::RequestError;
use crate::node::Node;

/// Written next to the snapshot's files; the listing reads it.
const INFO_FILE: &str = "snapshot.json";

impl Node {
    fn snapshots_dir(&self) -> PathBuf {
        self.data_dir.join("snapshots")
    }

    fn snapshot_dir(&self, name: &str) -> Result<PathBuf, RequestError> {
        if !valid_snapshot_name(name) {
            return Err(RequestError::Invalid(format!(
                "invalid snapshot name {name:?}: use 1 to 64 characters from A-Z a-z 0-9 . _ - and do not start with a dot"
            )));
        }
        Ok(self.snapshots_dir().join(name))
    }

    /// Takes a snapshot of this node's storage named `name`.
    pub async fn take_snapshot(&self, name: &str) -> Result<SnapshotInfo, RequestError> {
        let dir = self.snapshot_dir(name)?;
        let storage = self.storage.clone();
        let parent = self.snapshots_dir();
        let node_id = self.id.to_string();
        let name = name.to_string();
        let started = std::time::Instant::now();
        let info = tokio::task::spawn_blocking(move || -> Result<SnapshotInfo, RequestError> {
            std::fs::create_dir_all(&parent).map_err(io_error)?;
            let files = storage.snapshot(&dir).map_err(|e| match e {
                tidedb_storage::StorageError::Io(io)
                    if io.kind() == std::io::ErrorKind::AlreadyExists =>
                {
                    RequestError::Conflict(format!("snapshot {name:?} already exists"))
                }
                other => other.into(),
            })?;
            let info = SnapshotInfo {
                node_id,
                name,
                created_ms: SystemClock.now_ms(),
                files: files
                    .into_iter()
                    .map(|f| SnapshotFileInfo {
                        path: f.path,
                        bytes: f.bytes,
                    })
                    .collect(),
            };
            let json = serde_json::to_vec_pretty(&info).expect("snapshot info serializes");
            if let Err(e) = std::fs::write(dir.join(INFO_FILE), json) {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(io_error(e));
            }
            Ok(info)
        })
        .await
        .map_err(|e| RequestError::Internal(e.to_string()))??;
        tracing::info!(
            snapshot = %info.name,
            files = info.files.len(),
            bytes = info.files.iter().map(|f| f.bytes).sum::<u64>(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "took a snapshot"
        );
        Ok(info)
    }

    /// The snapshots kept on this node, oldest first.
    pub async fn list_snapshots(&self) -> Result<Vec<SnapshotInfo>, RequestError> {
        let dir = self.snapshots_dir();
        tokio::task::spawn_blocking(move || {
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
                Err(e) => return Err(io_error(e)),
            };
            let mut list = Vec::new();
            for entry in entries {
                let path = entry.map_err(io_error)?.path().join(INFO_FILE);
                // A directory without its info file is a snapshot being taken.
                if let Ok(data) = std::fs::read(&path) {
                    match serde_json::from_slice::<SnapshotInfo>(&data) {
                        Ok(info) => list.push(info),
                        Err(e) => {
                            tracing::warn!(file = %path.display(), error = %e, "ignoring an unreadable snapshot info file")
                        }
                    }
                }
            }
            list.sort_by(|a, b| (a.created_ms, &a.name).cmp(&(b.created_ms, &b.name)));
            Ok(list)
        })
        .await
        .map_err(|e| RequestError::Internal(e.to_string()))?
    }

    async fn snapshot_info(&self, name: &str) -> Result<SnapshotInfo, RequestError> {
        let dir = self.snapshot_dir(name)?;
        let data = tokio::fs::read(dir.join(INFO_FILE)).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                RequestError::NotFound(format!("snapshot {name:?} not found"))
            } else {
                io_error(e)
            }
        })?;
        serde_json::from_slice(&data)
            .map_err(|e| RequestError::Internal(format!("snapshot {name:?}: {e}")))
    }

    /// The path of one file of a snapshot. Only files the snapshot lists can be named, so a
    /// request cannot reach any other file.
    pub async fn snapshot_file(
        &self,
        name: &str,
        file: &str,
    ) -> Result<(PathBuf, u64), RequestError> {
        let info = self.snapshot_info(name).await?;
        let f = info.files.iter().find(|f| f.path == file).ok_or_else(|| {
            RequestError::NotFound(format!("snapshot {name:?} has no file {file:?}"))
        })?;
        Ok((self.snapshot_dir(name)?.join(&f.path), f.bytes))
    }

    /// Deletes a snapshot. Files that compaction has replaced meanwhile are freed now.
    pub async fn delete_snapshot(&self, name: &str) -> Result<(), RequestError> {
        let dir = self.snapshot_dir(name)?;
        match tokio::fs::remove_dir_all(&dir).await {
            Ok(()) => {
                tracing::info!(snapshot = %name, "deleted a snapshot");
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(RequestError::NotFound(
                format!("snapshot {name:?} not found"),
            )),
            Err(e) => Err(io_error(e)),
        }
    }

    /// Stores records on their replicas with the timestamps they carry, at the given
    /// consistency level. Like a write, replicas that are down or fail get hints; unlike a
    /// write, the records keep their timestamps, so loading a backup restores the newest
    /// version of every key. The clock moves past the newest loaded timestamp first, so writes
    /// made after the load get higher timestamps than the loaded data and win.
    pub async fn load(
        self: &Arc<Self>,
        records: Vec<Record>,
        cl: Consistency,
    ) -> Result<usize, RequestError> {
        for r in &records {
            r.validate()?;
        }
        if let Some(newest) = records.iter().map(|r| r.ts).max()
            && self.hlc.observe(newest).is_some()
        {
            self.metrics.clock_drift_warnings.inc();
        }
        let records = Arc::new(records);
        // Which records each node stores, and how many acknowledgements each record needs.
        let mut per_target: HashMap<Uuid, Vec<usize>> = HashMap::new();
        let mut needs = Vec::with_capacity(records.len());
        for (i, r) in records.iter().enumerate() {
            let Placement { replicas, pending } = self.placement(&r.key);
            if replicas.is_empty() {
                return Err(RequestError::Unavailable(
                    "no node owns this key yet; the cluster is still forming".into(),
                ));
            }
            for &t in replicas.iter().chain(pending.iter()) {
                per_target.entry(t).or_default().push(i);
            }
            // At local_quorum only the replicas in this node's region count.
            needs.push(self.voters(cl, &replicas)?);
        }
        // A batch can be large; give it more time than a single write.
        let timeout = self.config.request_timeout().max(Duration::from_secs(30));
        let mut sends = JoinSet::new();
        for (target, idx) in per_target {
            if target != self.id && !self.membership.is_alive(target) {
                for i in idx {
                    self.store_hint(target, records[i].clone());
                }
                continue;
            }
            let node = self.clone();
            let records = records.clone();
            sends.spawn(async move {
                let batch: Vec<Record> = idx.iter().map(|&i| records[i].clone()).collect();
                let result = node.replicate_to(target, batch, timeout).await;
                if let Err(e) = &result {
                    tracing::debug!(target = %Node::short_id(target), error = %e, "load to a replica failed; storing hints");
                    for &i in &idx {
                        node.store_hint(target, records[i].clone());
                    }
                }
                (target, result.is_ok())
            });
        }
        let mut stored: HashSet<Uuid> = HashSet::new();
        while let Some(done) = sends.join_next().await {
            let (target, ok) = done.map_err(|e| RequestError::Internal(e.to_string()))?;
            if ok {
                stored.insert(target);
            }
        }
        for (replicas, required) in needs {
            let acks = replicas.iter().filter(|t| stored.contains(t)).count();
            if acks < required {
                return Err(RequestError::InsufficientReplicas {
                    what: "load".into(),
                    required,
                    answered: acks,
                });
            }
        }
        Ok(records.len())
    }
}

fn io_error(e: std::io::Error) -> RequestError {
    RequestError::Internal(format!("snapshot: {e}"))
}
