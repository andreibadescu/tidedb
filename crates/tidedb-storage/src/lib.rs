//! TideDB storage engine: a log-structured merge tree (LSM tree).
//!
//! In plain words: writing to the middle of a file is slow and appending is fast, so the
//! engine never edits files in place.
//!
//! 1. A write is appended to the write-ahead log ([`wal`]) and put in a sorted in-memory
//!    table ([`memtable`]). Once the log is on disk the write is acknowledged.
//! 2. When the memtable is full it is written out as an immutable sorted file ([`sstable`]),
//!    and that part of the log is deleted.
//! 3. In the background, files of similar size are merged ([`Engine::maybe_compact`]),
//!    keeping only the newest version of each key and dropping expired tombstones.
//!
//! Records are sorted by `(token, key)` where `token = xxh3_64(key)`. The cluster splits the
//! hash ring into token ranges, so "every key in range X" becomes one sequential scan.
//! For each key the version with the highest timestamp wins, whatever order writes arrive in.

pub mod bloom;
pub mod codec;
mod engine;
mod error;
mod manifest;
pub mod memtable;
pub mod snapshot;
pub mod sstable;
pub mod wal;

pub use engine::{CompactionStats, Engine, EngineOptions, EngineStats, ScanPage, SnapshotFile};
pub use error::{Result, StorageError};
pub use wal::SyncMode;

/// Position of a key on the hash ring. Stable across versions and platforms.
pub fn token(key: &[u8]) -> u64 {
    xxhash_rust::xxh3::xxh3_64(key)
}

/// Fsyncs a directory so that file creations, renames and deletions inside it are durable.
/// Does nothing when `fsync` is off.
pub(crate) fn sync_dir(dir: &std::path::Path, fsync: bool) -> std::io::Result<()> {
    if fsync {
        std::fs::File::open(dir)?.sync_all()
    } else {
        Ok(())
    }
}

/// Forces a file's data to disk. Does nothing when `fsync` is off.
pub(crate) fn sync_file(file: &std::fs::File, fsync: bool) -> std::io::Result<()> {
    if fsync { file.sync_data() } else { Ok(()) }
}
