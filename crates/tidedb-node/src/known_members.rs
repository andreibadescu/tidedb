//! The members a node knows, kept in `<data-dir>/members.json`.
//!
//! Membership lives in memory and is spread by gossip. Without this file, a node that restarts
//! knows only itself until a peer gossips to it, and a seed with no other seed to ask would
//! serve requests with a ring of one node, writing every key to itself alone. With it, the node
//! starts with the members (and so the ring) it had. What it loads is treated like any gossiped
//! state: newer information replaces it, and members that send no heartbeat are marked down
//! after the failure timeout.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::membership::{MemberState, Status};

const FILE: &str = "members.json";

#[derive(Serialize, Deserialize)]
struct Stored {
    members: Vec<StoredMember>,
}

/// A member state as gossip carries it, plus the zone, which gossip carries beside it.
#[derive(Serialize, Deserialize)]
struct StoredMember {
    #[serde(flatten)]
    state: MemberState,
    #[serde(default)]
    zone: String,
}

pub fn path(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

/// The stored members; none if the file does not exist. The error names the file.
pub fn load(dir: &Path) -> Result<Vec<MemberState>, String> {
    let path = path(dir);
    let data = match std::fs::read(&path) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let stored: Stored = serde_json::from_slice(&data)
        .map_err(|e| format!("cannot parse {}: {e}", path.display()))?;
    Ok(stored
        .members
        .into_iter()
        .map(|m| MemberState {
            zone: m.zone,
            ..m.state
        })
        .collect())
}

/// Writes the members atomically (a temporary file, then a rename).
pub fn save(dir: &Path, members: &[MemberState]) -> std::io::Result<()> {
    let stored = Stored {
        members: members
            .iter()
            .map(|m| StoredMember {
                state: m.clone(),
                zone: m.zone.clone(),
            })
            .collect(),
    };
    let tmp = dir.join("members.json.tmp");
    std::fs::write(
        &tmp,
        serde_json::to_vec_pretty(&stored).expect("members serialize"),
    )?;
    std::fs::rename(&tmp, path(dir))
}

/// What must change for the file to be written again: heartbeats change only the version, so
/// a steady cluster does not rewrite it.
pub type Fingerprint = Vec<(Uuid, String, String, u64, Status, String)>;

pub fn fingerprint(members: &[MemberState]) -> Fingerprint {
    let mut f: Fingerprint = members
        .iter()
        .map(|m| {
            (
                m.id,
                m.peer_addr.clone(),
                m.client_addr.clone(),
                m.generation,
                m.status,
                m.zone.clone(),
            )
        })
        .collect();
    f.sort_by_key(|(id, ..)| *id);
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(id: u128, zone: &str) -> MemberState {
        MemberState {
            id: Uuid::from_u128(id),
            peer_addr: format!("10.0.0.{id}:7071"),
            client_addr: format!("10.0.0.{id}:7070"),
            generation: 2,
            version: 17,
            status: Status::Up,
            tokens: vec![1, 2, 3],
            left_at_ms: 0,
            zone: zone.into(),
        }
    }

    #[test]
    fn members_round_trip_with_their_zones() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()).unwrap(), Vec::new(), "no file: no members");
        let members = vec![member(1, "a"), member(2, "")];
        save(dir.path(), &members).unwrap();
        assert_eq!(load(dir.path()).unwrap(), members);
        assert!(!dir.path().join("members.json.tmp").exists());
    }

    #[test]
    fn a_damaged_file_is_named_in_the_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(path(dir.path()), "{\"members\": [").unwrap();
        let err = load(dir.path()).unwrap_err();
        assert!(
            err.contains("members.json") && err.contains("cannot parse"),
            "{err}"
        );
    }

    #[test]
    fn heartbeats_do_not_change_the_fingerprint() {
        let a = vec![member(2, ""), member(1, "a")];
        let mut b = vec![member(1, "a"), member(2, "")];
        b[0].version += 100;
        assert_eq!(fingerprint(&a), fingerprint(&b));
        b[1].status = Status::Leaving;
        assert_ne!(fingerprint(&a), fingerprint(&b));
    }
}
