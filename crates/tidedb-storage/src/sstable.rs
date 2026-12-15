//! SSTable ("sorted string table"): an immutable file of records sorted by `(token, key)`.
//!
//! ```text
//! [data block]*         ~4 KiB of sorted entries (len: u32 | postcard record), then crc32
//! [index section]       first (token, key) of every data block + offset, then crc32
//! [bloom section]       bloom filter over all keys, then crc32
//! [meta section]        entry count, token and timestamp bounds, then crc32
//! [footer]              section offsets, format version, crc32, magic number (64 bytes)
//! ```
//!
//! Files are written to a `.tmp` name, fsynced and renamed, so a crash never leaves a
//! half-written file under a real name. Every block checksum is verified when a file is
//! opened, so a corrupt file stops startup instead of returning wrong data later.

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tidedb_types::{Record, Timestamp};

use crate::bloom::{Bloom, key_hash};
use crate::{Result, StorageError, token};

pub const MAGIC: u64 = 0x5449_4445_4442_5353; // "TIDEDBSS"
pub const FORMAT_VERSION: u32 = 1;
pub const BLOCK_SIZE: usize = 4096;
const FOOTER_LEN: usize = 64;

pub fn table_path(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("{id:06}.sst"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IndexEntry {
    first_token: u64,
    first_key: Vec<u8>,
    offset: u64,
    len: u32,
}

/// Summary of a table, kept in memory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    pub count: u64,
    pub tombstones: u64,
    pub min_token: u64,
    pub max_token: u64,
    pub min_ts: Timestamp,
    pub max_ts: Timestamp,
}

/// Writes a new table. Records must be added in strictly increasing `(token, key)` order.
pub struct SstWriter {
    file: BufWriter<File>,
    tmp: PathBuf,
    path: PathBuf,
    offset: u64,
    block: Vec<u8>,
    block_first: Option<(u64, Vec<u8>)>,
    index: Vec<IndexEntry>,
    hashes: Vec<u128>,
    meta: Meta,
    last: Option<(u64, Vec<u8>)>,
    fsync: bool,
}

impl SstWriter {
    pub fn create(dir: &Path, id: u64, fsync: bool) -> Result<Self> {
        let path = table_path(dir, id);
        let tmp = path.with_extension("sst.tmp");
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        Ok(Self {
            file: BufWriter::new(file),
            tmp,
            path,
            offset: 0,
            block: Vec::with_capacity(BLOCK_SIZE * 2),
            block_first: None,
            index: Vec::new(),
            hashes: Vec::new(),
            meta: Meta {
                min_token: u64::MAX,
                min_ts: Timestamp::new(u64::MAX, u32::MAX, u32::MAX),
                ..Meta::default()
            },
            last: None,
            fsync,
        })
    }

    pub fn add(&mut self, record: &Record) -> Result<()> {
        let t = token(&record.key);
        debug_assert!(
            self.last
                .as_ref()
                .is_none_or(|(lt, lk)| (*lt, lk.as_slice()) < (t, record.key.as_slice())),
            "records must be added in (token, key) order"
        );
        if self.block_first.is_none() {
            self.block_first = Some((t, record.key.clone()));
        }
        let entry = postcard::to_allocvec(record).expect("records always serialize");
        self.block
            .extend_from_slice(&(entry.len() as u32).to_le_bytes());
        self.block.extend_from_slice(&entry);
        self.hashes.push(key_hash(&record.key));
        let m = &mut self.meta;
        m.count += 1;
        m.tombstones += record.is_tombstone() as u64;
        m.min_token = m.min_token.min(t);
        m.max_token = m.max_token.max(t);
        m.min_ts = m.min_ts.min(record.ts);
        m.max_ts = m.max_ts.max(record.ts);
        self.last = Some((t, record.key.clone()));
        if self.block.len() >= BLOCK_SIZE {
            self.finish_block()?;
        }
        Ok(())
    }

    pub fn count(&self) -> u64 {
        self.meta.count
    }

    fn finish_block(&mut self) -> Result<()> {
        let Some((first_token, first_key)) = self.block_first.take() else {
            return Ok(());
        };
        self.file.write_all(&self.block)?;
        self.file
            .write_all(&crc32fast::hash(&self.block).to_le_bytes())?;
        self.index.push(IndexEntry {
            first_token,
            first_key,
            offset: self.offset,
            len: self.block.len() as u32,
        });
        self.offset += self.block.len() as u64 + 4;
        self.block.clear();
        Ok(())
    }

    fn write_section(&mut self, data: &[u8]) -> Result<(u64, u64)> {
        let off = self.offset;
        self.file.write_all(data)?;
        self.file.write_all(&crc32fast::hash(data).to_le_bytes())?;
        self.offset += data.len() as u64 + 4;
        Ok((off, data.len() as u64))
    }

    /// Writes the index, bloom filter, meta and footer, then makes the file durable.
    pub fn finish(mut self) -> Result<PathBuf> {
        self.finish_block()?;
        let index = postcard::to_allocvec(&self.index).expect("index serializes");
        let bloom = Bloom::from_hashes(&self.hashes).encode();
        let meta = postcard::to_allocvec(&self.meta).expect("meta serializes");
        let (io, il) = self.write_section(&index)?;
        let (bo, bl) = self.write_section(&bloom)?;
        let (mo, ml) = self.write_section(&meta)?;
        let mut footer = Vec::with_capacity(FOOTER_LEN);
        for v in [io, il, bo, bl, mo, ml] {
            footer.extend_from_slice(&v.to_le_bytes());
        }
        footer.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
        footer.extend_from_slice(&crc32fast::hash(&footer).to_le_bytes());
        footer.extend_from_slice(&MAGIC.to_le_bytes());
        self.file.write_all(&footer)?;
        let file = self.file.into_inner().map_err(|e| e.into_error())?;
        crate::sync_file(&file, self.fsync)?;
        std::fs::rename(&self.tmp, &self.path)?;
        crate::sync_dir(
            self.path.parent().expect("table has a parent dir"),
            self.fsync,
        )?;
        Ok(self.path)
    }
}

/// An open, immutable table.
#[derive(Debug)]
pub struct SsTable {
    pub id: u64,
    pub path: PathBuf,
    pub size: u64,
    pub meta: Meta,
    file: File,
    index: Vec<IndexEntry>,
    bloom: Bloom,
}

impl SsTable {
    /// Opens a table and verifies every checksum in it.
    pub fn open(path: &Path, id: u64) -> Result<Self> {
        let corrupt = |reason: &str| StorageError::corrupt(path, reason);
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        if size < FOOTER_LEN as u64 {
            return Err(corrupt("file is shorter than the footer"));
        }
        let mut footer = [0u8; FOOTER_LEN];
        file.read_exact_at(&mut footer, size - FOOTER_LEN as u64)?;
        let u64_at = |i: usize| u64::from_le_bytes(footer[i..i + 8].try_into().unwrap());
        if u64_at(56) != MAGIC {
            return Err(corrupt("bad magic number"));
        }
        if crc32fast::hash(&footer[..52]) != u32::from_le_bytes(footer[52..56].try_into().unwrap())
        {
            return Err(corrupt("footer checksum mismatch"));
        }
        let version = u32::from_le_bytes(footer[48..52].try_into().unwrap());
        if version != FORMAT_VERSION {
            return Err(corrupt(&format!("unsupported format version {version}")));
        }
        let section = |off: u64, len: u64, name: &str| -> Result<Vec<u8>> {
            if off + len + 4 > size {
                return Err(corrupt(&format!("{name} section out of bounds")));
            }
            let mut buf = vec![0u8; len as usize + 4];
            file.read_exact_at(&mut buf, off)?;
            let crc = u32::from_le_bytes(buf[len as usize..].try_into().unwrap());
            buf.truncate(len as usize);
            if crc32fast::hash(&buf) != crc {
                return Err(corrupt(&format!("{name} checksum mismatch")));
            }
            Ok(buf)
        };
        let index: Vec<IndexEntry> = postcard::from_bytes(&section(u64_at(0), u64_at(8), "index")?)
            .map_err(|_| corrupt("index does not decode"))?;
        let bloom = Bloom::decode(&section(u64_at(16), u64_at(24), "bloom")?)
            .ok_or_else(|| corrupt("bloom filter does not decode"))?;
        let meta: Meta = postcard::from_bytes(&section(u64_at(32), u64_at(40), "meta")?)
            .map_err(|_| corrupt("meta does not decode"))?;
        let table = Self {
            id,
            path: path.to_path_buf(),
            size,
            meta,
            file,
            index,
            bloom,
        };
        for i in 0..table.index.len() {
            table.read_block_raw(i)?;
        }
        Ok(table)
    }

    pub fn may_contain(&self, key: &[u8]) -> bool {
        self.bloom.may_contain(key)
    }

    pub fn block_count(&self) -> usize {
        self.index.len()
    }

    fn read_block_raw(&self, i: usize) -> Result<Vec<u8>> {
        let e = &self.index[i];
        let mut buf = vec![0u8; e.len as usize + 4];
        self.file.read_exact_at(&mut buf, e.offset)?;
        let crc = u32::from_le_bytes(buf[e.len as usize..].try_into().unwrap());
        buf.truncate(e.len as usize);
        if crc32fast::hash(&buf) != crc {
            return Err(StorageError::corrupt(
                &self.path,
                format!("data block {i} checksum mismatch"),
            ));
        }
        Ok(buf)
    }

    fn read_block(&self, i: usize) -> Result<Vec<Record>> {
        let raw = self.read_block_raw(i)?;
        let mut out = Vec::new();
        let mut pos = 0;
        while pos < raw.len() {
            let bad = || StorageError::corrupt(&self.path, format!("data block {i} is malformed"));
            let len = u32::from_le_bytes(raw.get(pos..pos + 4).ok_or_else(bad)?.try_into().unwrap())
                as usize;
            let entry = raw.get(pos + 4..pos + 4 + len).ok_or_else(bad)?;
            out.push(postcard::from_bytes(entry).map_err(|_| bad())?);
            pos += 4 + len;
        }
        Ok(out)
    }

    /// Looks a key up. Callers check [`SsTable::may_contain`] first.
    pub fn get(&self, token: u64, key: &[u8]) -> Result<Option<Record>> {
        let idx = self
            .index
            .partition_point(|e| (e.first_token, e.first_key.as_slice()) <= (token, key));
        if idx == 0 {
            return Ok(None);
        }
        Ok(self.read_block(idx - 1)?.into_iter().find(|r| r.key == key))
    }

    /// Calls `f` for every record whose token is in the inclusive interval `[lo, hi]`, in order.
    pub fn scan(&self, lo: u64, hi: u64, f: &mut dyn FnMut(Record)) -> Result<()> {
        if self.meta.count == 0 || hi < self.meta.min_token || lo > self.meta.max_token {
            return Ok(());
        }
        let start = self
            .index
            .partition_point(|e| e.first_token < lo)
            .saturating_sub(1);
        for b in start..self.index.len() {
            if self.index[b].first_token > hi {
                break;
            }
            for r in self.read_block(b)? {
                let t = token(&r.key);
                if t > hi {
                    return Ok(());
                }
                if t >= lo {
                    f(r);
                }
            }
        }
        Ok(())
    }

    /// Iterates over every record, in order, one block at a time.
    pub fn iter(self: &Arc<Self>) -> SstIter {
        SstIter {
            table: self.clone(),
            block: 0,
            buf: Vec::new().into_iter(),
            after: None,
        }
    }

    /// Iterates, in order, over the records after the position `(token, key)`: it starts at
    /// the block that holds that position (found in the block index) and skips what comes
    /// before it in that block.
    pub fn iter_from(self: &Arc<Self>, token: u64, key: &[u8]) -> SstIter {
        let block = self
            .index
            .partition_point(|e| (e.first_token, e.first_key.as_slice()) <= (token, key))
            .saturating_sub(1);
        SstIter {
            table: self.clone(),
            block,
            buf: Vec::new().into_iter(),
            after: Some((token, key.to_vec())),
        }
    }
}

/// Streaming iterator over a table, used by compaction and paged scans.
pub struct SstIter {
    table: Arc<SsTable>,
    block: usize,
    buf: std::vec::IntoIter<Record>,
    /// Records up to this position are skipped (only in the first block read).
    after: Option<(u64, Vec<u8>)>,
}

impl Iterator for SstIter {
    type Item = Result<Record>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(r) = self.buf.next() {
                if let Some((t, k)) = &self.after {
                    if (token(&r.key), &r.key) <= (*t, k) {
                        continue;
                    }
                    self.after = None;
                }
                return Some(Ok(r));
            }
            if self.block >= self.table.index.len() {
                return None;
            }
            match self.table.read_block(self.block) {
                Ok(records) => self.buf = records.into_iter(),
                Err(e) => return Some(Err(e)),
            }
            self.block += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted_records(n: usize) -> Vec<Record> {
        let mut recs: Vec<Record> = (0..n)
            .map(|i| {
                if i.is_multiple_of(10) {
                    Record::tombstone(format!("key-{i}"), Timestamp::new(i as u64, 0, 1))
                } else {
                    Record::put(
                        format!("key-{i}"),
                        format!("value-{i}"),
                        Timestamp::new(i as u64, 0, 1),
                    )
                }
            })
            .collect();
        recs.sort_by(|a, b| (token(&a.key), &a.key).cmp(&(token(&b.key), &b.key)));
        recs
    }

    fn write(dir: &Path, records: &[Record]) -> Arc<SsTable> {
        let mut w = SstWriter::create(dir, 1, true).unwrap();
        for r in records {
            w.add(r).unwrap();
        }
        let path = w.finish().unwrap();
        Arc::new(SsTable::open(&path, 1).unwrap())
    }

    #[test]
    fn round_trip_lookup_and_iteration() {
        let dir = tempfile::tempdir().unwrap();
        let records = sorted_records(5_000);
        let table = write(dir.path(), &records);
        assert!(table.block_count() > 10);
        assert_eq!(table.meta.count, 5_000);
        assert_eq!(table.meta.tombstones, 500);
        for r in records.iter().step_by(7) {
            assert!(table.may_contain(&r.key));
            assert_eq!(table.get(token(&r.key), &r.key).unwrap().as_ref(), Some(r));
        }
        let all: Vec<Record> = table.iter().map(|r| r.unwrap()).collect();
        assert_eq!(all, records);
    }

    #[test]
    fn missing_keys_are_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let table = write(dir.path(), &sorted_records(1_000));
        let mut bloom_passes = 0;
        for i in 0..1_000 {
            let key = format!("missing-{i}");
            if table.may_contain(key.as_bytes()) {
                bloom_passes += 1;
                assert_eq!(
                    table.get(token(key.as_bytes()), key.as_bytes()).unwrap(),
                    None
                );
            }
        }
        assert!(
            bloom_passes < 50,
            "bloom filter let {bloom_passes} of 1000 missing keys through"
        );
    }

    #[test]
    fn range_scan_returns_exactly_the_range() {
        let dir = tempfile::tempdir().unwrap();
        let records = sorted_records(3_000);
        let table = write(dir.path(), &records);
        let (lo, hi) = (u64::MAX / 4, u64::MAX / 2);
        let mut got = Vec::new();
        table.scan(lo, hi, &mut |r| got.push(r)).unwrap();
        let expected: Vec<Record> = records
            .into_iter()
            .filter(|r| (lo..=hi).contains(&token(&r.key)))
            .collect();
        assert!(!expected.is_empty());
        assert_eq!(got, expected);
    }

    #[test]
    fn flipped_byte_is_a_checksum_error_naming_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let table = write(dir.path(), &sorted_records(2_000));
        let path = table.path.clone();
        drop(table);
        for offset in [100usize, 9_000] {
            let mut data = std::fs::read(&path).unwrap();
            data[offset] ^= 0x01;
            let copy = dir.path().join(format!("{offset:06}.sst"));
            std::fs::write(&copy, &data).unwrap();
            let err = SsTable::open(&copy, 2).unwrap_err();
            let msg = err.to_string();
            assert!(matches!(err, StorageError::Corrupt { .. }), "{msg}");
            assert!(
                msg.contains(&copy.display().to_string()) && msg.contains("checksum"),
                "{msg}"
            );
        }
        let mut data = std::fs::read(&path).unwrap();
        let n = data.len();
        data[n - 1] ^= 0xff;
        std::fs::write(&path, &data).unwrap();
        assert!(
            SsTable::open(&path, 1)
                .unwrap_err()
                .to_string()
                .contains("magic")
        );
    }
}
