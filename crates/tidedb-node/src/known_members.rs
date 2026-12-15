//! The members a node knows, kept in `<data-dir>/members.json`.
//!
//! Membership lives in memory and is spread by gossip. Without this file, a node that restarts
//! knows only itself until a peer gossips to it, and a seed with no other seed to ask would
//! serve requests with a ring of one node, writing every key to itself alone. With it, the node
//! starts with the members (and so the ring) it had. What it loads is treated like any gossiped
//! state: newer information replaces it, and members that send no heartbeat are marked down
//! after the failure timeout.

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::membership::{MemberState, Status};
use crate::ring::Location;

const FILE: &str = "members.json";

#[derive(Serialize, Deserialize)]
struct Stored {
    members: Vec<StoredMember>,
}

/// A member state as gossip carries it, plus the zone and region, which gossip carries beside
/// it. A file written before regions has no `region` and reads as none.
#[derive(Serialize, Deserialize)]
struct StoredMember {
    #[serde(flatten)]
    state: MemberState,
    #[serde(default)]
    zone: String,
    #[serde(default)]
    region: String,
}

pub fn path(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

/// The stored members; none if the file does not exist. The error names the file, and a file
/// that parses but cannot be what this node wrote (a member listed twice, a member without
/// tokens) is an error too, so a damaged file is ignored rather than merged.
pub fn load(dir: &Path) -> Result<Vec<MemberState>, String> {
    let path = path(dir);
    let data = match std::fs::read(&path) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let stored: Stored = serde_json::from_slice(&data)
        .map_err(|e| format!("cannot parse {}: {e}", path.display()))?;
    let mut seen = HashSet::new();
    for m in &stored.members {
        let id = m.state.id;
        if !seen.insert(id) {
            return Err(format!("{} lists member {id} twice", path.display()));
        }
        if m.state.tokens.is_empty() {
            return Err(format!(
                "{} lists member {id} without tokens",
                path.display()
            ));
        }
    }
    Ok(stored
        .members
        .into_iter()
        .map(|m| MemberState {
            location: Location::new(m.region, m.zone),
            ..m.state
        })
        .collect())
}

/// Writes the members atomically: a temporary file, then a rename. With `fsync` the file's
/// data is forced to disk before the rename and the directory after it, so a power loss or OS
/// crash leaves either the old file or the new one. Writes happen only when the members
/// change, so the cost is small.
pub fn save(dir: &Path, members: &[MemberState], fsync: bool) -> std::io::Result<()> {
    let stored = Stored {
        members: members
            .iter()
            .map(|m| StoredMember {
                state: m.clone(),
                zone: m.location.zone.clone(),
                region: m.location.region.clone(),
            })
            .collect(),
    };
    let tmp = dir.join("members.json.tmp");
    {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(&serde_json::to_vec_pretty(&stored).expect("members serialize"))?;
        if fsync {
            file.sync_all()?;
        }
    }
    std::fs::rename(&tmp, path(dir))?;
    if fsync {
        std::fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// What must change for the file to be written again: heartbeats change only the version, so
/// a steady cluster does not rewrite it.
pub type Fingerprint = Vec<(Uuid, String, String, u64, Status, Location)>;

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
                m.location.clone(),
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
        in_region(id, "", zone)
    }

    fn in_region(id: u128, region: &str, zone: &str) -> MemberState {
        MemberState {
            id: Uuid::from_u128(id),
            peer_addr: format!("10.0.0.{id}:7071"),
            client_addr: format!("10.0.0.{id}:7070"),
            generation: 2,
            version: 17,
            status: Status::Up,
            tokens: vec![1, 2, 3],
            left_at_ms: 0,
            location: Location::new(region, zone),
        }
    }

    #[test]
    fn members_round_trip_with_their_zones() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()).unwrap(), Vec::new(), "no file: no members");
        let members = vec![member(1, "a"), member(2, "")];
        save(dir.path(), &members, false).unwrap();
        assert_eq!(load(dir.path()).unwrap(), members);
        assert!(!dir.path().join("members.json.tmp").exists());
        // The durable path (the default outside tests) writes the same file.
        let more = vec![member(1, "a"), member(2, ""), in_region(3, "eu-west", "b")];
        save(dir.path(), &more, true).unwrap();
        assert_eq!(load(dir.path()).unwrap(), more);
        assert!(!dir.path().join("members.json.tmp").exists());
    }

    #[test]
    fn a_file_from_before_regions_reads_without_regions() {
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), &[member(1, "a")], false).unwrap();
        let mut json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path(dir.path())).unwrap()).unwrap();
        json["members"][0]
            .as_object_mut()
            .unwrap()
            .remove("region")
            .expect("the file names the region");
        std::fs::write(path(dir.path()), json.to_string()).unwrap();
        assert_eq!(load(dir.path()).unwrap(), vec![member(1, "a")]);
    }

    #[test]
    fn a_member_listed_twice_or_without_tokens_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), &[member(1, "a"), member(1, "b")], false).unwrap();
        let err = load(dir.path()).unwrap_err();
        assert!(
            err.contains("members.json") && err.contains("twice"),
            "{err}"
        );

        let mut no_tokens = member(2, "");
        no_tokens.tokens.clear();
        save(dir.path(), &[member(1, "a"), no_tokens], false).unwrap();
        let err = load(dir.path()).unwrap_err();
        assert!(
            err.contains("members.json") && err.contains("without tokens"),
            "{err}"
        );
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
        let mut c = a.clone();
        c[0].location.region = "eu-west".into();
        assert_ne!(
            fingerprint(&a),
            fingerprint(&c),
            "a region change is written"
        );
    }
}
