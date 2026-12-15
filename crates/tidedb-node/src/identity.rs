//! Node identity, stored in `<data-dir>/node.json`.
//!
//! The node ID is created on first start and reused after every restart, so a node keeps its
//! ring positions. The generation goes up by one on each start, which lets gossip tell a
//! restarted node's fresh state apart from stale rumours about its previous run.
//!
//! The node's zone and region are stored too and never change: a node that moved to another
//! zone or region would change the replica lists of many keys at once, with no data streamed
//! to their new replicas.

use std::io::Write;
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
    /// The zone given on first start (empty: none). Data directories from before zones have none.
    #[serde(default)]
    pub zone: String,
    /// The region given on first start (empty: none). Data directories from before regions have none.
    #[serde(default)]
    pub region: String,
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
    #[error(
        "data directory {dir} was created in {stored}, but this node is configured for {configured}; to move a node to another zone or region, decommission it and add it again with an empty data directory"
    )]
    WrongLocation {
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

    /// Loads the identity (bumping the generation) or creates a new one. `fsync` is passed to
    /// [`Identity::save`].
    pub fn load_or_create(
        dir: &Path,
        cluster_name: &str,
        zone: &str,
        region: &str,
        now_ms: u64,
        fsync: bool,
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
                if id.zone != zone {
                    let name = |z: &str| {
                        if z.is_empty() {
                            "no zone".to_string()
                        } else {
                            format!("zone '{z}'")
                        }
                    };
                    return Err(IdentityError::WrongLocation {
                        dir: dir.to_path_buf(),
                        stored: name(&id.zone),
                        configured: name(zone),
                    });
                }
                if id.region != region {
                    let name = |r: &str| {
                        if r.is_empty() {
                            "no region".to_string()
                        } else {
                            format!("region '{r}'")
                        }
                    };
                    return Err(IdentityError::WrongLocation {
                        dir: dir.to_path_buf(),
                        stored: name(&id.region),
                        configured: name(region),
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
                    zone: zone.to_string(),
                    region: region.to_string(),
                },
                previous_last_seen_ms: None,
            },
            Err(e) => return Err(io(e)),
        };
        loaded.identity.save(dir, fsync)?;
        Ok(loaded)
    }

    /// Writes the identity atomically: a temporary file, then a rename. With `fsync` the file's
    /// data is forced to disk before the rename and the directory after it, so a power loss or
    /// OS crash leaves either the old file or the new one, never an empty `node.json` that would
    /// stop the node from starting. It is written at start, every 10 seconds (the last-seen
    /// time), when the node finishes joining or is decommissioned, and at shutdown: two syncs
    /// every 10 seconds cost little.
    pub fn save(&self, dir: &Path, fsync: bool) -> Result<(), IdentityError> {
        let path = dir.join(FILE);
        let tmp = dir.join("node.json.tmp");
        let io = |source| IdentityError::Io {
            path: path.clone(),
            source,
        };
        {
            let mut file = std::fs::File::create(&tmp).map_err(io)?;
            file.write_all(&serde_json::to_vec_pretty(self).expect("identity serializes"))
                .map_err(io)?;
            if fsync {
                file.sync_all().map_err(io)?;
            }
        }
        std::fs::rename(&tmp, &path).map_err(io)?;
        if fsync {
            std::fs::File::open(dir)
                .and_then(|d| d.sync_all())
                .map_err(io)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_keeps_identity_and_bumps_generation() {
        let dir = tempfile::tempdir().unwrap();
        let first = Identity::load_or_create(dir.path(), "prod", "", "", 1_000, false).unwrap();
        assert_eq!(first.previous_last_seen_ms, None);
        assert_eq!(first.identity.generation, 1);
        let second = Identity::load_or_create(dir.path(), "prod", "", "", 2_000, false).unwrap();
        assert_eq!(second.identity.node_id, first.identity.node_id);
        assert_eq!(second.identity.generation, 2);
        assert_eq!(second.previous_last_seen_ms, Some(1_000));
        // The durable path (the default outside tests) writes the same file.
        let third = Identity::load_or_create(dir.path(), "prod", "", "", 3_000, true).unwrap();
        assert_eq!(third.identity.node_id, first.identity.node_id);
        assert_eq!(third.identity.generation, 3);
        assert_eq!(third.previous_last_seen_ms, Some(2_000));
        assert!(!dir.path().join("node.json.tmp").exists());
    }

    #[test]
    fn wrong_cluster_names_both() {
        let dir = tempfile::tempdir().unwrap();
        Identity::load_or_create(dir.path(), "prod", "", "", 1, false).unwrap();
        let err = Identity::load_or_create(dir.path(), "staging", "", "", 2, false)
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("'prod'") && err.contains("'staging'"), "{err}");
    }

    #[test]
    fn zone_is_pinned_at_first_start() {
        let dir = tempfile::tempdir().unwrap();
        let first = Identity::load_or_create(dir.path(), "prod", "a", "", 1, false).unwrap();
        assert_eq!(first.identity.zone, "a");
        let again = Identity::load_or_create(dir.path(), "prod", "a", "", 2, false).unwrap();
        assert_eq!(again.identity.zone, "a");
        let err = Identity::load_or_create(dir.path(), "prod", "b", "", 3, false)
            .err()
            .unwrap()
            .to_string();
        assert!(
            err.contains("zone 'a'") && err.contains("zone 'b'"),
            "{err}"
        );
        assert!(err.contains("decommission"), "{err}");
        let err = Identity::load_or_create(dir.path(), "prod", "", "", 4, false)
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("zone 'a'") && err.contains("no zone"), "{err}");
    }

    #[test]
    fn identity_from_before_zones_has_no_zone() {
        let dir = tempfile::tempdir().unwrap();
        let old = r#"{"format_version":1,"node_id":"6f1c2a52-3b5e-4c8e-9d0a-1b2c3d4e5f60","cluster_name":"prod","generation":4,"last_seen_ms":10,"bootstrapped":true}"#;
        std::fs::write(dir.path().join(FILE), old).unwrap();
        let err = Identity::load_or_create(dir.path(), "prod", "b", "", 20, false)
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("no zone") && err.contains("zone 'b'"), "{err}");
        let loaded = Identity::load_or_create(dir.path(), "prod", "", "", 30, false).unwrap();
        assert_eq!(loaded.identity.zone, "");
        assert_eq!(loaded.identity.generation, 5);
    }

    #[test]
    fn region_is_pinned_at_first_start() {
        let dir = tempfile::tempdir().unwrap();
        let first = Identity::load_or_create(dir.path(), "prod", "a", "eu", 1, false).unwrap();
        assert_eq!(
            (first.identity.zone.as_str(), first.identity.region.as_str()),
            ("a", "eu")
        );
        Identity::load_or_create(dir.path(), "prod", "a", "eu", 2, false).unwrap();
        for (other, named) in [("us", "region 'us'"), ("", "no region")] {
            let err = Identity::load_or_create(dir.path(), "prod", "a", other, 3, false)
                .err()
                .unwrap()
                .to_string();
            assert!(err.contains("region 'eu'") && err.contains(named), "{err}");
            assert!(err.contains("decommission"), "{err}");
        }
        // A data directory from before regions has none, and refuses one.
        let old_dir = tempfile::tempdir().unwrap();
        let old = r#"{"format_version":1,"node_id":"6f1c2a52-3b5e-4c8e-9d0a-1b2c3d4e5f60","cluster_name":"prod","generation":4,"last_seen_ms":10,"bootstrapped":true,"zone":"a"}"#;
        std::fs::write(old_dir.path().join(FILE), old).unwrap();
        let err = Identity::load_or_create(old_dir.path(), "prod", "a", "us", 20, false)
            .err()
            .unwrap()
            .to_string();
        assert!(
            err.contains("no region") && err.contains("region 'us'"),
            "{err}"
        );
        let loaded = Identity::load_or_create(old_dir.path(), "prod", "a", "", 30, false).unwrap();
        assert_eq!(
            (loaded.identity.region.as_str(), loaded.identity.generation),
            ("", 5)
        );
    }
}
