//! Node identity, stored in `<data-dir>/node.json`.
//!
//! The node ID is created on first start and reused after every restart, so a node keeps its
//! ring positions. The generation goes up by one on each start, which lets gossip tell a
//! restarted node's fresh state apart from stale rumours about its previous run.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

const FILE: &str = "node.json";
const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub format_version: u32,
    pub node_id: Uuid,
    pub cluster_name: String,
    pub generation: u64,
    /// Wall-clock time the node was last known to be running.
    pub last_seen_ms: u64,
    /// True once the node has received its share of the data (or started a new cluster).
    pub bootstrapped: bool,
    /// True once the node has been decommissioned. It then never rejoins.
    #[serde(default)]
    pub decommissioned: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    #[error(
        "data directory {dir} belongs to cluster '{stored}', but this node is configured for cluster '{configured}'"
    )]
    WrongCluster {
        dir: PathBuf,
        stored: String,
        configured: String,
    },
    #[error("cannot read or write {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path} is not valid: {reason}")]
    Invalid { path: PathBuf, reason: String },
}

/// The identity, plus the last-seen time from before this start.
pub struct Loaded {
    pub identity: Identity,
    pub previous_last_seen_ms: Option<u64>,
}

impl Identity {
    /// The 32-bit tiebreak this node writes into its timestamps.
    pub fn tiebreak(&self) -> u32 {
        u32::from_be_bytes(self.node_id.as_bytes()[..4].try_into().unwrap())
    }

    /// Loads the identity (bumping the generation) or creates a new one.
    pub fn load_or_create(
        dir: &Path,
        cluster_name: &str,
        now_ms: u64,
    ) -> Result<Loaded, IdentityError> {
        let path = dir.join(FILE);
        let io = |source| IdentityError::Io {
            path: path.clone(),
            source,
        };
        std::fs::create_dir_all(dir).map_err(io)?;
        let loaded = match std::fs::read(&path) {
            Ok(data) => {
                let mut id: Identity =
                    serde_json::from_slice(&data).map_err(|e| IdentityError::Invalid {
                        path: path.clone(),
                        reason: e.to_string(),
                    })?;
                if id.cluster_name != cluster_name {
                    return Err(IdentityError::WrongCluster {
                        dir: dir.to_path_buf(),
                        stored: id.cluster_name,
                        configured: cluster_name.to_string(),
                    });
                }
                let previous = id.last_seen_ms;
                id.generation += 1;
                id.last_seen_ms = now_ms;
                Loaded {
                    identity: id,
                    previous_last_seen_ms: Some(previous),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Loaded {
                identity: Identity {
                    format_version: FORMAT_VERSION,
                    node_id: Uuid::new_v4(),
                    cluster_name: cluster_name.to_string(),
                    generation: 1,
                    last_seen_ms: now_ms,
                    bootstrapped: false,
                    decommissioned: false,
                },
                previous_last_seen_ms: None,
            },
            Err(e) => return Err(io(e)),
        };
        loaded.identity.save(dir)?;
        Ok(loaded)
    }

    /// Writes the identity atomically.
    pub fn save(&self, dir: &Path) -> Result<(), IdentityError> {
        let path = dir.join(FILE);
        let tmp = dir.join("node.json.tmp");
        let io = |source| IdentityError::Io {
            path: path.clone(),
            source,
        };
        std::fs::write(
            &tmp,
            serde_json::to_vec_pretty(self).expect("identity serializes"),
        )
        .map_err(io)?;
        std::fs::rename(&tmp, &path).map_err(io)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_keeps_identity_and_bumps_generation() {
        let dir = tempfile::tempdir().unwrap();
        let first = Identity::load_or_create(dir.path(), "prod", 1_000).unwrap();
        assert_eq!(first.previous_last_seen_ms, None);
        assert_eq!(first.identity.generation, 1);
        let second = Identity::load_or_create(dir.path(), "prod", 2_000).unwrap();
        assert_eq!(second.identity.node_id, first.identity.node_id);
        assert_eq!(second.identity.generation, 2);
        assert_eq!(second.previous_last_seen_ms, Some(1_000));
    }

    #[test]
    fn wrong_cluster_names_both() {
        let dir = tempfile::tempdir().unwrap();
        Identity::load_or_create(dir.path(), "prod", 1).unwrap();
        let err = Identity::load_or_create(dir.path(), "staging", 2)
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("'prod'") && err.contains("'staging'"), "{err}");
    }
}
