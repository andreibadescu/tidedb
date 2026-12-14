//! Hinted handoff.
//!
//! When a replica is down or does not answer, the coordinator keeps the write as a *hint*:
//! the record plus who it was meant for, appended to `hints/<target-node-id>.log` in the same
//! checksummed framing as the write-ahead log. A background loop delivers hints once the target
//! is up again. Hints never count towards a consistency level; they are an optimisation that
//! speeds up recovery. Anything they miss (too old, file full, lost) is fixed by anti-entropy repair.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tidedb_storage::codec::{FrameEnd, decode_frames, encode_frame};
use tidedb_types::Record;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Hint {
    created_ms: u64,
    record: Record,
}

/// Hints loaded for delivery.
#[derive(Debug, Default)]
pub struct Loaded {
    pub records: Vec<Record>,
    /// Hints dropped because they were older than the hint window.
    pub expired: usize,
}

pub struct HintStore {
    dir: PathBuf,
    max_bytes: u64,
    window_ms: u64,
    open: Mutex<HashMap<Uuid, File>>,
}

impl HintStore {
    pub fn open(dir: &Path, max_bytes: u64, window_ms: u64) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        Ok(Self {
            dir: dir.to_path_buf(),
            max_bytes,
            window_ms,
            open: Mutex::new(HashMap::new()),
        })
    }

    fn path(&self, target: Uuid, suffix: &str) -> PathBuf {
        self.dir.join(format!("{target}.{suffix}"))
    }

    /// Appends a hint for `target`. Returns false if the target's hint file is full.
    pub fn append(&self, target: Uuid, record: Record, now_ms: u64) -> bool {
        let payload = postcard::to_allocvec(&Hint {
            created_ms: now_ms,
            record,
        })
        .expect("hints serialize");
        let mut frame = Vec::with_capacity(payload.len() + 8);
        encode_frame(&payload, &mut frame);
        let mut open = self.open.lock().unwrap();
        let result = (|| -> std::io::Result<bool> {
            let file = match open.entry(target) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(v) => v.insert(
                    OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(self.path(target, "log"))?,
                ),
            };
            if file.metadata()?.len() + frame.len() as u64 > self.max_bytes {
                return Ok(false);
            }
            file.write_all(&frame)?;
            Ok(true)
        })();
        match result {
            Ok(true) => true,
            Ok(false) => {
                tracing::warn!(target = %crate::node::Node::short_id(target), "hint file is full; dropping the hint (repair will fix the replica)");
                false
            }
            Err(e) => {
                tracing::warn!(target = %crate::node::Node::short_id(target), error = %e, "cannot store hint");
                false
            }
        }
    }

    /// Nodes that have hints waiting.
    pub fn targets(&self) -> Vec<Uuid> {
        let mut out: Vec<Uuid> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let id = name
                    .strip_suffix(".log")
                    .or_else(|| name.strip_suffix(".delivering"))?;
                Uuid::parse_str(id).ok()
            })
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Takes the hints for `target` out of the append file and returns those still inside
    /// the hint window. Call [`HintStore::commit`] after delivering them; until then they stay
    /// on disk and are returned again by the next `load`.
    pub fn load(&self, target: Uuid, now_ms: u64) -> std::io::Result<Loaded> {
        let delivering = self.path(target, "delivering");
        {
            let mut open = self.open.lock().unwrap();
            let log = self.path(target, "log");
            if !delivering.exists() && log.exists() {
                open.remove(&target);
                std::fs::rename(&log, &delivering)?;
            }
        }
        let mut out = Loaded::default();
        let data = match std::fs::read(&delivering) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e),
        };
        let (frames, end) = decode_frames(&data);
        if end != FrameEnd::Clean {
            tracing::warn!(target = %crate::node::Node::short_id(target), "ignoring a damaged record at the end of a hint file");
        }
        for frame in frames {
            let Ok(hint) = postcard::from_bytes::<Hint>(frame) else {
                continue;
            };
            if now_ms.saturating_sub(hint.created_ms) > self.window_ms {
                out.expired += 1;
            } else {
                out.records.push(hint.record);
            }
        }
        Ok(out)
    }

    /// Forgets the hints returned by the last [`HintStore::load`] (they were delivered).
    pub fn commit(&self, target: Uuid) -> std::io::Result<()> {
        match std::fs::remove_file(self.path(target, "delivering")) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Deletes every hint for `target` (it left the cluster).
    pub fn drop_target(&self, target: Uuid) {
        self.open.lock().unwrap().remove(&target);
        let _ = std::fs::remove_file(self.path(target, "log"));
        let _ = std::fs::remove_file(self.path(target, "delivering"));
    }

    /// Number of hints waiting for `target` (including expired ones not yet dropped).
    pub fn pending(&self, target: Uuid) -> usize {
        let _guard = self.open.lock().unwrap();
        ["log", "delivering"]
            .iter()
            .filter_map(|s| std::fs::read(self.path(target, s)).ok())
            .map(|d| decode_frames(&d).0.len())
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tidedb_types::Timestamp;

    fn rec(i: u64) -> Record {
        Record::put(format!("k{i}"), "v", Timestamp::new(i, 0, 0))
    }

    #[test]
    fn append_load_commit() {
        let dir = tempfile::tempdir().unwrap();
        let store = HintStore::open(dir.path(), 1 << 20, 60_000).unwrap();
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        for i in 0..5 {
            assert!(store.append(a, rec(i), 1_000));
        }
        store.append(b, rec(9), 1_000);
        assert_eq!(store.targets(), vec![a, b]);
        assert_eq!(store.pending(a), 5);
        let loaded = store.load(a, 2_000).unwrap();
        assert_eq!(loaded.records, (0..5).map(rec).collect::<Vec<_>>());
        // New hints arriving during delivery go to a fresh file and are not lost.
        store.append(a, rec(5), 2_000);
        assert_eq!(store.pending(a), 6);
        // Without commit, the same hints are returned again (delivery failed).
        assert_eq!(store.load(a, 2_000).unwrap().records.len(), 5);
        store.commit(a).unwrap();
        assert_eq!(store.load(a, 2_000).unwrap().records, vec![rec(5)]);
        store.commit(a).unwrap();
        assert_eq!(store.pending(a), 0);
        assert_eq!(store.targets(), vec![b]);
    }

    #[test]
    fn hints_survive_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let a = Uuid::from_u128(1);
        HintStore::open(dir.path(), 1 << 20, 60_000)
            .unwrap()
            .append(a, rec(1), 1_000);
        let store = HintStore::open(dir.path(), 1 << 20, 60_000).unwrap();
        assert_eq!(store.load(a, 1_000).unwrap().records, vec![rec(1)]);
    }

    #[test]
    fn full_hint_file_drops_new_hints() {
        let dir = tempfile::tempdir().unwrap();
        let store = HintStore::open(dir.path(), 200, 60_000).unwrap();
        let a = Uuid::from_u128(1);
        let stored = (0..20).filter(|i| store.append(a, rec(*i), 1_000)).count();
        assert!(stored > 0 && stored < 20, "{stored}");
        assert_eq!(store.pending(a), stored);
    }

    #[test]
    fn expired_hints_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let store = HintStore::open(dir.path(), 1 << 20, 10_000).unwrap();
        let a = Uuid::from_u128(1);
        store.append(a, rec(1), 1_000);
        store.append(a, rec(2), 9_000);
        let loaded = store.load(a, 15_000).unwrap();
        assert_eq!(loaded.records, vec![rec(2)]);
        assert_eq!(loaded.expired, 1);
    }
}
