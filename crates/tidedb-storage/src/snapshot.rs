//! Reading snapshots taken with [`crate::Engine::snapshot`].
//!
//! A snapshot directory looks like a data directory without a write-ahead log: a `MANIFEST`
//! listing SSTables and the SSTables in `sst/`. Restoring a backup opens the snapshots of every
//! node and merges them: replicas hold copies of the same keys, possibly in different versions,
//! and the merge keeps the version with the highest timestamp, as a read would.

use std::path::Path;
use std::sync::Arc;

use tidedb_types::Record;

use crate::engine::MergeIter;
use crate::manifest::Manifest;
use crate::sstable::{SsTable, table_path};
use crate::{Result, StorageError};

/// Opens the SSTables of the snapshot in `dir` read-only, verifying every checksum.
pub fn open_tables(dir: &Path) -> Result<Vec<Arc<SsTable>>> {
    let manifest = Manifest::load(dir)?
        .ok_or_else(|| StorageError::corrupt(dir.join("MANIFEST"), "missing"))?;
    let sst = dir.join("sst");
    manifest
        .sstables
        .iter()
        .map(|&id| Ok(Arc::new(SsTable::open(&table_path(&sst, id), id)?)))
        .collect()
}

/// The SSTables the `MANIFEST` of the snapshot in `dir` names, as paths relative to `dir`
/// (`sst/000042.sst`): the files [`open_tables`] reads besides the `MANIFEST` itself.
pub fn table_files(dir: &Path) -> Result<Vec<String>> {
    let manifest = Manifest::load(dir)?
        .ok_or_else(|| StorageError::corrupt(dir.join("MANIFEST"), "missing"))?;
    Ok(manifest
        .sstables
        .iter()
        .map(|&id| {
            let file = table_path(Path::new(""), id);
            format!("sst/{}", file.display())
        })
        .collect())
}

/// Merges tables (of one or several snapshots) into one record per key: the version with the
/// highest timestamp, tombstones included, in `(token, key)` order. Memory use is one record
/// per table.
pub fn merge_newest(tables: &[Arc<SsTable>]) -> impl Iterator<Item = Result<Record>> + use<> {
    MergeIter::new(tables.iter().map(|t| t.iter()).collect()).map(|r| r.map(|(record, _)| record))
}
