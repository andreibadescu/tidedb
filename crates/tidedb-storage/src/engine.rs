use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tidedb_types::{Clock, Record, SystemClock, TokenRange};

use crate::codec::{FrameEnd, record_frame};
use crate::manifest::{self, Manifest};
use crate::memtable::Memtable;
use crate::sstable::{SsTable, SstIter, SstWriter, table_path};
use crate::wal::{self, SyncMode, Wal};
use crate::{Result, StorageError, token};

/// Tuning knobs of the storage engine.
#[derive(Clone)]
pub struct EngineOptions {
    /// Flush the memtable to an SSTable once it holds about this many bytes.
    pub memtable_bytes: usize,
    pub sync: SyncMode,
    /// Merge SSTables once this many of similar size exist.
    pub compaction_threshold: usize,
    /// Tables smaller than this count as this size when grouping by size, so that small
    /// tables are merged together (Cassandra's `min_sstable_size`).
    pub min_tier_bytes: u64,
    /// Tombstones older than this are dropped by compaction.
    pub gc_grace: Duration,
    /// Flush and compact automatically on a background thread.
    pub background: bool,
    /// Wall clock used to age tombstones.
    pub clock: Arc<dyn Clock>,
    /// Force data to disk at the points described above. Turning this off is unsafe: a
    /// power loss or OS crash loses data. It exists for tests and throwaway clusters,
    /// like etcd's `--unsafe-no-fsync`. A process crash still loses nothing, because
    /// written data is already in the operating system's cache.
    pub fsync: bool,
}

impl Default for EngineOptions {
    fn default() -> Self {
        Self {
            memtable_bytes: 4 * 1024 * 1024,
            sync: SyncMode::Always,
            compaction_threshold: 4,
            min_tier_bytes: 1024 * 1024,
            gc_grace: Duration::from_secs(10 * 24 * 3600),
            background: true,
            clock: Arc::new(SystemClock),
            fsync: true,
        }
    }
}

impl std::fmt::Debug for EngineOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineOptions")
            .field("memtable_bytes", &self.memtable_bytes)
            .field("sync", &self.sync)
            .field("compaction_threshold", &self.compaction_threshold)
            .field("gc_grace", &self.gc_grace)
            .field("background", &self.background)
            .field("fsync", &self.fsync)
            .finish()
    }
}

/// Counters exposed for logs, tests and (later) metrics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EngineStats {
    pub sstables: usize,
    /// Total size of the live SSTables.
    pub disk_bytes: u64,
    pub memtable_bytes: usize,
    pub flushes: u64,
    pub compactions: u64,
    pub reads: u64,
    /// SSTable lookups that had to read a data block.
    pub sstable_reads: u64,
    /// SSTable lookups skipped because the bloom filter said "definitely not here".
    pub bloom_skips: u64,
    pub tombstones_purged: u64,
}

/// One page of a token interval, from [`Engine::scan_page`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanPage {
    /// The newest version of each key, tombstones included, in `(token, key)` order.
    pub records: Vec<Record>,
    /// Whether the interval holds records after the last one.
    pub more: bool,
}

/// A file of a snapshot: its path relative to the snapshot directory and its size.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SnapshotFile {
    pub path: String,
    pub bytes: u64,
}

/// What a compaction did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompactionStats {
    pub input_tables: usize,
    pub records_written: u64,
    /// Older versions dropped because a newer version of the same key exists.
    pub versions_dropped: u64,
    pub tombstones_purged: u64,
    /// Records dropped by a cleanup filter (keys this node no longer owns).
    pub filtered: u64,
}

#[derive(Clone)]
struct State {
    active: Arc<Memtable>,
    immutable: Option<Arc<Memtable>>,
    /// Newest first.
    tables: Vec<Arc<SsTable>>,
}

#[derive(Default)]
struct Counters {
    flushes: AtomicU64,
    compactions: AtomicU64,
    reads: AtomicU64,
    sstable_reads: AtomicU64,
    bloom_skips: AtomicU64,
    tombstones_purged: AtomicU64,
}

struct Inner {
    dir: PathBuf,
    sst_dir: PathBuf,
    wal_dir: PathBuf,
    opts: EngineOptions,
    _lock: File,
    /// Writes hold this shared; freezing the memtable holds it exclusively, so a write is
    /// never logged in one WAL segment and stored in the next memtable.
    gate: RwLock<()>,
    state: RwLock<State>,
    wal: Wal,
    /// Serializes flushes and compactions, the only writers of the manifest.
    maintenance: Mutex<()>,
    manifest: Mutex<Manifest>,
    next_id: AtomicU64,
    flush_requested: AtomicBool,
    closed: AtomicBool,
    counters: Counters,
    bg_tx: Mutex<Option<Sender<Bg>>>,
}

enum Bg {
    Flush,
    Compact,
}

/// The single-node storage engine. All methods are synchronous; call them from a
/// blocking-friendly thread.
pub struct Engine {
    inner: Arc<Inner>,
    bg: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("dir", &self.inner.dir)
            .finish()
    }
}

impl Engine {
    /// Opens (or creates) the engine in `dir`, recovering from any previous crash.
    pub fn open(dir: impl AsRef<Path>, opts: EngineOptions) -> Result<Self> {
        let started = Instant::now();
        let dir = dir.as_ref().to_path_buf();
        let sst_dir = dir.join("sst");
        let wal_dir = dir.join("wal");
        std::fs::create_dir_all(&sst_dir)?;
        std::fs::create_dir_all(&wal_dir)?;

        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("LOCK"))?;
        if lock.try_lock().is_err() {
            return Err(StorageError::Locked(dir));
        }

        let mut manifest = Manifest::load(&dir)?.unwrap_or(Manifest {
            format_version: manifest::FORMAT_VERSION,
            next_file_id: 1,
            sstables: Vec::new(),
        });

        // Remove leftovers of a crash during a flush or compaction: anything that is not in
        // the manifest was never committed.
        let mut max_id = manifest.next_file_id.saturating_sub(1);
        for entry in std::fs::read_dir(&sst_dir)?.filter_map(|e| e.ok()) {
            let name = entry.file_name().to_string_lossy().into_owned();
            let id = name
                .strip_suffix(".sst")
                .and_then(|s| s.parse::<u64>().ok());
            if name.ends_with(".tmp") || id.is_some_and(|id| !manifest.sstables.contains(&id)) {
                tracing::warn!(file = %name, "removing uncommitted SSTable left by a crash");
                std::fs::remove_file(entry.path())?;
            }
            if let Some(id) = id {
                max_id = max_id.max(id);
            }
        }
        let mut tables = Vec::new();
        for &id in &manifest.sstables {
            tables.push(Arc::new(SsTable::open(&table_path(&sst_dir, id), id)?));
        }
        tables.sort_by_key(|t| Reverse(t.id));

        // Replay the write-ahead log into a memtable.
        let segments = wal::list_segments(&wal_dir)?;
        if let Some(&last) = segments.last() {
            max_id = max_id.max(last);
        }
        let next_id = AtomicU64::new(max_id + 1);
        let recovered = Memtable::new();
        let mut replayed = 0usize;
        for &seg in &segments {
            let path = wal::segment_path(&wal_dir, seg);
            let (records, end) = wal::replay(&path)?;
            replayed += records.len();
            match end {
                FrameEnd::Clean => {}
                FrameEnd::Torn => {
                    tracing::warn!(segment = %path.display(), "ignoring a partly written record at the end of the write-ahead log")
                }
                FrameEnd::Corrupt => {
                    tracing::warn!(segment = %path.display(), "ignoring a corrupt record and everything after it in the write-ahead log")
                }
            }
            records.into_iter().for_each(|r| recovered.insert(r));
        }
        // Persist what was replayed as an SSTable, so recovery never has to carry old
        // segments forward. Then the old segments can go.
        if !recovered.is_empty() {
            let id = next_id.fetch_add(1, Ordering::SeqCst);
            let table = write_table(&sst_dir, id, recovered.records().into_iter(), opts.fsync)?;
            if let Some(table) = table {
                manifest.sstables.push(table.id);
                tables.insert(0, Arc::new(table));
            }
        }
        manifest.next_file_id = next_id.load(Ordering::SeqCst);
        manifest.save(&dir, opts.fsync)?;
        for &seg in &segments {
            std::fs::remove_file(wal::segment_path(&wal_dir, seg))?;
        }
        let wal = Wal::open(
            &wal_dir,
            next_id.fetch_add(1, Ordering::SeqCst),
            opts.sync,
            opts.fsync,
        )?;

        tracing::info!(
            dir = %dir.display(),
            sstables = tables.len(),
            replayed_records = replayed,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "storage engine opened"
        );

        let background = opts.background;
        let inner = Arc::new(Inner {
            dir,
            sst_dir,
            wal_dir,
            opts,
            _lock: lock,
            gate: RwLock::new(()),
            state: RwLock::new(State {
                active: Arc::new(Memtable::new()),
                immutable: None,
                tables,
            }),
            wal,
            maintenance: Mutex::new(()),
            manifest: Mutex::new(manifest),
            next_id,
            flush_requested: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            counters: Counters::default(),
            bg_tx: Mutex::new(None),
        });
        let engine = Engine {
            inner,
            bg: Mutex::new(None),
        };
        if background {
            engine.start_background()?;
            engine.inner.request(Bg::Compact);
        }
        Ok(engine)
    }

    fn start_background(&self) -> Result<()> {
        let (tx, rx) = mpsc::channel::<Bg>();
        let weak: Weak<Inner> = Arc::downgrade(&self.inner);
        let handle = std::thread::Builder::new()
            .name("tidedb-compaction".into())
            .spawn(move || {
                while let Ok(msg) = rx.recv() {
                    let Some(inner) = weak.upgrade() else { return };
                    let result = match msg {
                        Bg::Flush => inner
                            .flush()
                            .map(|_| ())
                            .and_then(|_| inner.compact_until_settled()),
                        Bg::Compact => inner.compact_until_settled(),
                    };
                    if let Err(e) = result {
                        tracing::error!(error = %e, "background flush or compaction failed");
                    }
                }
            })?;
        *self.inner.bg_tx.lock().unwrap() = Some(tx);
        *self.bg.lock().unwrap() = Some(handle);
        Ok(())
    }

    fn stop_background(&self) {
        self.inner.bg_tx.lock().unwrap().take();
        if let Some(h) = self.bg.lock().unwrap().take() {
            let _ = h.join();
        }
    }

    pub fn dir(&self) -> &Path {
        &self.inner.dir
    }

    /// Stores a record. A version with a higher timestamp already stored is kept instead.
    /// Returns once the write is durable according to the WAL sync mode.
    pub fn put(&self, record: Record) -> Result<()> {
        record.validate()?;
        self.inner.check_open()?;
        let frame = record_frame(&record);
        let active = {
            let _gate = self.inner.gate.read().unwrap();
            self.inner.wal.append(frame)?;
            let active = self.inner.state.read().unwrap().active.clone();
            active.insert(record);
            active
        };
        if active.approx_size() >= self.inner.opts.memtable_bytes
            && !self.inner.flush_requested.swap(true, Ordering::SeqCst)
        {
            if self.inner.opts.background {
                self.inner.request(Bg::Flush);
            } else {
                self.inner.flush()?;
            }
        }
        Ok(())
    }

    /// Stores many records (used by replication batches, hints and repair).
    pub fn put_batch(&self, records: impl IntoIterator<Item = Record>) -> Result<()> {
        records.into_iter().try_for_each(|r| self.put(r))
    }

    /// Returns the newest version of `key`, which may be a tombstone.
    pub fn get(&self, key: &[u8]) -> Result<Option<Record>> {
        self.inner.check_open()?;
        let c = &self.inner.counters;
        c.reads.fetch_add(1, Ordering::Relaxed);
        let t = token(key);
        let state = self.inner.state.read().unwrap().clone();
        let mut best = state.active.get(t, key);
        if let Some(imm) = &state.immutable {
            best = Record::newest(best, imm.get(t, key));
        }
        for table in &state.tables {
            // A table whose newest record is older than what we already found cannot win.
            if best.as_ref().is_some_and(|b| b.ts >= table.meta.max_ts) {
                continue;
            }
            if t < table.meta.min_token || t > table.meta.max_token || !table.may_contain(key) {
                c.bloom_skips.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            c.sstable_reads.fetch_add(1, Ordering::Relaxed);
            best = Record::newest(best, table.get(t, key)?);
        }
        Ok(best)
    }

    /// Returns the value of `key`, or `None` if it does not exist or is deleted.
    pub fn get_value(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        Ok(self.get(key)?.and_then(|r| r.value))
    }

    /// Newest version of every key whose token is in `range`, sorted by `(token, key)`.
    pub fn scan_range(&self, range: TokenRange) -> Result<Vec<Record>> {
        self.inner.check_open()?;
        let state = self.inner.state.read().unwrap().clone();
        let mut out = Vec::new();
        for (lo, hi) in range.linear_parts() {
            let mut merged: BTreeMap<(u64, Vec<u8>), Record> = BTreeMap::new();
            let mut add = |r: Record| {
                let k = (token(&r.key), r.key.clone());
                match merged.get(&k) {
                    Some(existing) if existing.ts >= r.ts => {}
                    _ => {
                        merged.insert(k, r);
                    }
                }
            };
            state.active.range(lo, hi).into_iter().for_each(&mut add);
            if let Some(imm) = &state.immutable {
                imm.range(lo, hi).into_iter().for_each(&mut add);
            }
            for table in &state.tables {
                table.scan(lo, hi, &mut add)?;
            }
            out.extend(merged.into_values());
        }
        Ok(out)
    }

    /// One page of the token interval `[lo, hi]` (inclusive, not wrapping): the newest version
    /// of each key (tombstones included) that comes after the position `(lo, after)`, in
    /// `(token, key)` order. Without `after` the page starts at the first key of token `lo`.
    ///
    /// The page ends after `limit` records or once its keys and values hold `max_bytes` (both
    /// at least 1, so a page holds a record whenever one follows the start; a record larger
    /// than `max_bytes` comes alone); `more` tells whether records follow in the interval. Unlike
    /// [`Engine::scan_range`] this never loads the rest of the interval: it merges the
    /// memtables (copying at most `limit` records or `max_bytes` from each) with every SSTable
    /// read block by block from the block that holds the start position. A memtable copy cut
    /// short only covers the interval up to its last record, so the page stops there too.
    pub fn scan_page(
        &self,
        lo: u64,
        hi: u64,
        after: Option<&[u8]>,
        limit: usize,
        max_bytes: usize,
    ) -> Result<ScanPage> {
        self.inner.check_open()?;
        let mut page = ScanPage::default();
        if lo > hi {
            return Ok(page);
        }
        let limit = limit.max(1);
        // With 0 bytes no memtable record would be copied, so no memtable boundary would be
        // known and the page would come back empty.
        let max_bytes = max_bytes.max(1);
        // Keys are never empty, so "after (lo, [])" means "from the first key of token lo".
        let after = after.unwrap_or_default();
        let state = self.inner.state.read().unwrap().clone();
        let mut sources: Vec<Box<dyn Iterator<Item = Result<Record>>>> = Vec::new();
        // The smallest last position of a memtable copy that was cut short.
        let mut boundary: Option<(u64, Vec<u8>)> = None;
        for memtable in std::iter::once(&state.active).chain(state.immutable.as_ref()) {
            let (records, cut) = memtable.range_after(lo, after, hi, limit, max_bytes);
            if cut && let Some(last) = records.last() {
                let last = (token(&last.key), last.key.clone());
                if boundary.as_ref().is_none_or(|b| last < *b) {
                    boundary = Some(last);
                }
            }
            sources.push(Box::new(records.into_iter().map(Ok)));
        }
        for table in &state.tables {
            if table.meta.count == 0 || hi < table.meta.min_token || lo > table.meta.max_token {
                continue;
            }
            let records = table
                .iter_from(lo, after)
                .take_while(move |r| r.as_ref().map_or(true, |r| token(&r.key) <= hi));
            sources.push(Box::new(records));
        }
        let mut merged = MergeIter::new(sources);
        let mut bytes = 0usize;
        while page.records.len() < limit && bytes < max_bytes {
            let Some(next) = merged.next() else {
                page.more = boundary.is_some();
                return Ok(page);
            };
            let (record, _) = next?;
            if let Some((bt, bk)) = &boundary
                && (token(&record.key), &record.key) > (*bt, bk)
            {
                page.more = true;
                return Ok(page);
            }
            bytes += record.key.len() + record.value.as_ref().map_or(0, Vec::len);
            page.records.push(record);
        }
        // A memtable copy cut short may hold nothing more, but its memtable does.
        page.more = boundary.is_some() || merged.next().transpose()?.is_some();
        Ok(page)
    }

    /// Writes the memtable to a new SSTable now. Returns false if there was nothing to flush.
    pub fn flush(&self) -> Result<bool> {
        self.inner.check_open()?;
        self.inner.flush()
    }

    /// Runs size-tiered compaction until no group of similar-sized tables is left.
    pub fn maybe_compact(&self) -> Result<()> {
        self.inner.check_open()?;
        self.inner.compact_until_settled()
    }

    /// Takes a snapshot into `dest`, a new directory whose parent exists: flushes the
    /// memtable, then hard-links every live SSTable into `dest/sst/` and writes
    /// `dest/MANIFEST`, while no flush or compaction can change the list of files. The result
    /// is a valid engine directory holding every write made before the call. A hard link is a
    /// second name for the same file, so the snapshot costs no disk space until compaction
    /// deletes the original name, and it stays readable afterwards. Fails if `dest` exists.
    pub fn snapshot(&self, dest: &Path) -> Result<Vec<SnapshotFile>> {
        self.inner.check_open()?;
        // Fails atomically if `dest` exists, before anything else is touched.
        std::fs::create_dir(dest)?;
        let result = self.inner.snapshot(dest);
        if result.is_err() {
            let _ = std::fs::remove_dir_all(dest);
        }
        result
    }

    /// Merges every SSTable into one.
    pub fn compact(&self) -> Result<CompactionStats> {
        self.inner.check_open()?;
        self.inner.flush()?;
        self.inner.compact_all(None)
    }

    /// Flushes, then merges every SSTable into one, keeping only records whose token passes
    /// `keep`. Used by cleanup to drop data this node no longer replicates.
    pub fn compact_with_filter(&self, keep: &dyn Fn(u64) -> bool) -> Result<CompactionStats> {
        self.inner.check_open()?;
        self.inner.flush()?;
        self.inner.compact_all(Some(keep))
    }

    pub fn stats(&self) -> EngineStats {
        let state = self.inner.state.read().unwrap();
        let c = &self.inner.counters;
        EngineStats {
            sstables: state.tables.len(),
            disk_bytes: state.tables.iter().map(|t| t.size).sum(),
            memtable_bytes: state.active.approx_size(),
            flushes: c.flushes.load(Ordering::Relaxed),
            compactions: c.compactions.load(Ordering::Relaxed),
            reads: c.reads.load(Ordering::Relaxed),
            sstable_reads: c.sstable_reads.load(Ordering::Relaxed),
            bloom_skips: c.bloom_skips.load(Ordering::Relaxed),
            tombstones_purged: c.tombstones_purged.load(Ordering::Relaxed),
        }
    }

    /// Flushes the memtable, syncs the log and stops background work. Further calls fail
    /// with [`StorageError::Closed`].
    pub fn close(&self) -> Result<()> {
        if self.inner.closed.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.stop_background();
        let result = self.inner.flush().map(|_| ());
        self.inner.closed.store(true, Ordering::SeqCst);
        self.inner.wal.close()?;
        tracing::info!(dir = %self.inner.dir.display(), "storage engine closed");
        result
    }
}

impl Drop for Engine {
    /// Dropping without [`Engine::close`] behaves like a crash: nothing more is flushed,
    /// and the next open replays the write-ahead log.
    fn drop(&mut self) {
        self.stop_background();
    }
}

impl Inner {
    fn check_open(&self) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            Err(StorageError::Closed)
        } else {
            Ok(())
        }
    }

    fn request(&self, msg: Bg) {
        if let Some(tx) = self.bg_tx.lock().unwrap().as_ref() {
            let _ = tx.send(msg);
        }
    }

    fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::SeqCst)
    }

    fn save_manifest(&self, edit: impl FnOnce(&mut Manifest)) -> Result<()> {
        let mut m = self.manifest.lock().unwrap();
        let mut next = m.clone();
        edit(&mut next);
        next.next_file_id = self.next_id.load(Ordering::SeqCst);
        next.save(&self.dir, self.opts.fsync)?;
        *m = next;
        Ok(())
    }

    fn flush(&self) -> Result<bool> {
        let _maintenance = self.maintenance.lock().unwrap();
        self.flush_locked()
    }

    /// Links the live SSTables into `dest` (which exists and is empty) after a flush, holding
    /// the maintenance lock so that no compaction deletes a file before it is linked.
    fn snapshot(&self, dest: &Path) -> Result<Vec<SnapshotFile>> {
        let _maintenance = self.maintenance.lock().unwrap();
        self.flush_locked()?;
        let tables = self.state.read().unwrap().tables.clone();
        let sst = dest.join("sst");
        std::fs::create_dir(&sst)?;
        let mut files = Vec::new();
        let mut ids = Vec::new();
        for t in tables.iter().rev() {
            let link = table_path(&sst, t.id);
            std::fs::hard_link(&t.path, &link)?;
            ids.push(t.id);
            files.push(SnapshotFile {
                path: format!("sst/{}", link.file_name().unwrap().to_string_lossy()),
                bytes: t.size,
            });
        }
        crate::sync_dir(&sst, self.opts.fsync)?;
        let manifest = Manifest {
            format_version: manifest::FORMAT_VERSION,
            next_file_id: ids.iter().max().map_or(1, |m| m + 1),
            sstables: ids,
        };
        manifest.save(dest, self.opts.fsync)?;
        files.insert(
            0,
            SnapshotFile {
                path: manifest::FILE.to_string(),
                bytes: std::fs::metadata(dest.join(manifest::FILE))?.len(),
            },
        );
        tracing::info!(dir = %dest.display(), sstables = files.len() - 1, "took a snapshot");
        Ok(files)
    }

    /// Caller holds the maintenance lock.
    fn flush_locked(&self) -> Result<bool> {
        let started = Instant::now();
        // Freeze: swap in an empty memtable and start a new log segment, atomically with
        // respect to writes.
        let (frozen, new_segment) = {
            let _gate = self.gate.write().unwrap();
            let mut state = self.state.write().unwrap();
            // Cleared only now, while writers are held back: a writer that saw the full
            // memtable before the freeze must not queue a second, nearly empty flush.
            self.flush_requested.store(false, Ordering::SeqCst);
            if state.active.is_empty() {
                return Ok(false);
            }
            let segment = self.alloc_id();
            self.wal.rotate(segment)?;
            let frozen = std::mem::replace(&mut state.active, Arc::new(Memtable::new()));
            state.immutable = Some(frozen.clone());
            (frozen, segment)
        };
        let id = self.alloc_id();
        let table = write_table(
            &self.sst_dir,
            id,
            frozen.records().into_iter(),
            self.opts.fsync,
        )?
        .map(Arc::new);
        if let Some(t) = &table {
            self.save_manifest(|m| m.sstables.push(t.id))?;
        }
        {
            let mut state = self.state.write().unwrap();
            if let Some(t) = &table {
                state.tables.insert(0, t.clone());
            }
            state.immutable = None;
        }
        for seg in wal::list_segments(&self.wal_dir)? {
            if seg < new_segment {
                std::fs::remove_file(wal::segment_path(&self.wal_dir, seg))?;
            }
        }
        self.counters.flushes.fetch_add(1, Ordering::Relaxed);
        tracing::info!(
            sstable = id,
            records = frozen.len(),
            bytes = table.as_ref().map_or(0, |t| t.size),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "flushed memtable to SSTable"
        );
        Ok(true)
    }

    /// Picks the largest group of tables whose sizes are within 2x of each other, if it has
    /// at least `compaction_threshold` members. Tables under `min_tier_bytes` count as that
    /// size, so small tables are grouped together.
    fn pick_tier(&self) -> Option<Vec<Arc<SsTable>>> {
        let floor = self.opts.min_tier_bytes.max(1);
        let mut tables = self.state.read().unwrap().tables.clone();
        tables.sort_by_key(|t| t.size);
        let mut tiers: Vec<Vec<Arc<SsTable>>> = Vec::new();
        for t in tables {
            match tiers.last_mut() {
                Some(tier) if t.size.max(floor) <= tier[0].size.max(floor) * 2 => tier.push(t),
                _ => tiers.push(vec![t]),
            }
        }
        tiers
            .into_iter()
            .filter(|t| t.len() >= self.opts.compaction_threshold.max(2))
            .max_by_key(|t| t.len())
            .map(|mut t| {
                t.truncate(32);
                t
            })
    }

    fn compact_until_settled(&self) -> Result<()> {
        loop {
            let _maintenance = self.maintenance.lock().unwrap();
            let Some(tier) = self.pick_tier() else {
                return Ok(());
            };
            self.compact_tables(tier, None)?;
        }
    }

    fn compact_all(&self, keep: Option<&dyn Fn(u64) -> bool>) -> Result<CompactionStats> {
        let _maintenance = self.maintenance.lock().unwrap();
        let tables = self.state.read().unwrap().tables.clone();
        if tables.is_empty() {
            return Ok(CompactionStats::default());
        }
        self.compact_tables(tables, keep)
    }

    /// Merges `inputs` into one table. Caller holds the maintenance lock.
    fn compact_tables(
        &self,
        inputs: Vec<Arc<SsTable>>,
        keep: Option<&dyn Fn(u64) -> bool>,
    ) -> Result<CompactionStats> {
        let started = Instant::now();
        let state = self.state.read().unwrap().clone();
        let input_ids: Vec<u64> = inputs.iter().map(|t| t.id).collect();
        let others: Vec<Arc<SsTable>> = state
            .tables
            .iter()
            .filter(|t| !input_ids.contains(&t.id))
            .cloned()
            .collect();
        let memtables: Vec<Arc<Memtable>> = std::iter::once(state.active.clone())
            .chain(state.immutable.clone())
            .collect();
        let now_ms = self.opts.clock.now_ms();
        let grace_ms = self.opts.gc_grace.as_millis() as u64;
        let mut stats = CompactionStats {
            input_tables: inputs.len(),
            ..Default::default()
        };

        let id = self.alloc_id();
        let mut writer: Option<SstWriter> = None;
        for merged in MergeIter::new(inputs.iter().map(|t| t.iter()).collect()) {
            let (best, dropped) = merged?;
            stats.versions_dropped += dropped;
            let t = token(&best.key);
            if keep.is_some_and(|keep| !keep(t)) {
                stats.filtered += 1;
                continue;
            }
            if best.is_tombstone() && now_ms.saturating_sub(best.ts.wall_ms) > grace_ms {
                // Only purge if no table outside this compaction, and no memtable, might hold
                // an older value that the tombstone is still hiding.
                let shadowing = others.iter().any(|o| {
                    o.meta.min_ts < best.ts
                        && t >= o.meta.min_token
                        && t <= o.meta.max_token
                        && o.may_contain(&best.key)
                }) || memtables.iter().any(|m| m.contains(t, &best.key));
                if !shadowing {
                    stats.tombstones_purged += 1;
                    continue;
                }
            }
            if writer.is_none() {
                writer = Some(SstWriter::create(&self.sst_dir, id, self.opts.fsync)?);
            }
            writer.as_mut().unwrap().add(&best)?;
            stats.records_written += 1;
        }
        let output = match writer {
            Some(w) => {
                let path = w.finish()?;
                Some(Arc::new(SsTable::open(&path, id)?))
            }
            None => None,
        };
        self.save_manifest(|m| {
            m.sstables.retain(|t| !input_ids.contains(t));
            m.sstables.extend(output.as_ref().map(|t| t.id));
        })?;
        {
            let mut s = self.state.write().unwrap();
            s.tables.retain(|t| !input_ids.contains(&t.id));
            if let Some(t) = &output {
                s.tables.push(t.clone());
            }
            s.tables.sort_by_key(|t| Reverse(t.id));
        }
        // Readers that still hold an input table keep reading it through its open file handle.
        for table in &inputs {
            std::fs::remove_file(&table.path)?;
        }
        self.counters.compactions.fetch_add(1, Ordering::Relaxed);
        self.counters
            .tombstones_purged
            .fetch_add(stats.tombstones_purged, Ordering::Relaxed);
        tracing::info!(
            inputs = stats.input_tables,
            output = output.as_ref().map(|t| t.id),
            records = stats.records_written,
            versions_dropped = stats.versions_dropped,
            tombstones_purged = stats.tombstones_purged,
            filtered = stats.filtered,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "compacted SSTables"
        );
        Ok(stats)
    }
}

fn write_table(
    dir: &Path,
    id: u64,
    records: impl Iterator<Item = Record>,
    fsync: bool,
) -> Result<Option<SsTable>> {
    let mut writer = SstWriter::create(dir, id, fsync)?;
    for r in records {
        writer.add(&r)?;
    }
    if writer.count() == 0 {
        return Ok(None);
    }
    let path = writer.finish()?;
    Ok(Some(SsTable::open(&path, id)?))
}

/// K-way merge of sorted record iterators (tables, or memtable pages in [`Engine::scan_page`]).
/// Each source must hold at most one version of a key. Yields the newest version of each key
/// and how many older versions of it were skipped.
pub(crate) struct MergeIter<I = SstIter> {
    sources: Vec<I>,
    heap: BinaryHeap<Reverse<(u64, Vec<u8>, usize)>>,
    heads: Vec<Option<Record>>,
    error: Option<StorageError>,
}

impl<I: Iterator<Item = Result<Record>>> MergeIter<I> {
    pub(crate) fn new(sources: Vec<I>) -> Self {
        let n = sources.len();
        let mut m = Self {
            sources,
            heap: BinaryHeap::new(),
            heads: vec![None; n],
            error: None,
        };
        for i in 0..n {
            m.advance(i);
        }
        m
    }

    fn advance(&mut self, i: usize) {
        match self.sources[i].next() {
            Some(Ok(r)) => {
                self.heap.push(Reverse((token(&r.key), r.key.clone(), i)));
                self.heads[i] = Some(r);
            }
            Some(Err(e)) => self.error = Some(e),
            None => self.heads[i] = None,
        }
    }
}

impl<I: Iterator<Item = Result<Record>>> Iterator for MergeIter<I> {
    type Item = Result<(Record, u64)>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(e) = self.error.take() {
            return Some(Err(e));
        }
        let Reverse((t, key, i)) = self.heap.pop()?;
        let mut best = self.heads[i].take().expect("heap entry has a head");
        let mut dropped = 0;
        self.advance(i);
        while let Some(Reverse((t2, k2, _))) = self.heap.peek() {
            if *t2 != t || *k2 != key {
                break;
            }
            let Reverse((_, _, j)) = self.heap.pop().unwrap();
            let other = self.heads[j].take().expect("heap entry has a head");
            dropped += 1;
            if other.ts > best.ts {
                best = other;
            }
            self.advance(j);
        }
        if let Some(e) = self.error.take() {
            return Some(Err(e));
        }
        Some(Ok((best, dropped)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tidedb_types::{ManualClock, Timestamp};

    fn ts(n: u64) -> Timestamp {
        Timestamp::new(n, 0, 1)
    }

    fn opts() -> EngineOptions {
        EngineOptions {
            background: false,
            sync: SyncMode::Interval(Duration::from_millis(100)),
            ..Default::default()
        }
    }

    fn value(e: &Engine, key: &str) -> Option<Vec<u8>> {
        e.get_value(key.as_bytes()).unwrap()
    }

    #[test]
    fn store_read_overwrite_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(dir.path(), opts()).unwrap();
        e.put(Record::put("user:1", "alice", ts(10))).unwrap();
        assert_eq!(
            e.get(b"user:1").unwrap().unwrap(),
            Record::put("user:1", "alice", ts(10))
        );
        e.put(Record::tombstone("user:1", ts(20))).unwrap();
        assert_eq!(value(&e, "user:1"), None);
        let r = e.get(b"user:1").unwrap().unwrap();
        assert!(r.is_tombstone() && r.ts == ts(20));
        e.put(Record::put("user:1", "back", ts(30))).unwrap();
        assert_eq!(value(&e, "user:1").unwrap(), b"back");
    }

    #[test]
    fn rejects_invalid_records() {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(dir.path(), opts()).unwrap();
        assert!(matches!(
            e.put(Record::put("", "v", ts(1))),
            Err(StorageError::Invalid(_))
        ));
        let big = vec![0u8; tidedb_types::MAX_VALUE_LEN + 1];
        assert!(matches!(
            e.put(Record::put("k", big, ts(1))),
            Err(StorageError::Invalid(_))
        ));
        assert_eq!(e.get(b"k").unwrap(), None);
    }

    #[test]
    fn data_survives_flush_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        let o = EngineOptions {
            memtable_bytes: 64 * 1024,
            ..opts()
        };
        {
            let e = Engine::open(dir.path(), o.clone()).unwrap();
            for i in 0..5_000u64 {
                e.put(Record::put(format!("k{i}"), format!("v{i}-a"), ts(i)))
                    .unwrap();
            }
            for i in (0..5_000u64).step_by(3) {
                e.put(Record::put(
                    format!("k{i}"),
                    format!("v{i}-b"),
                    ts(10_000 + i),
                ))
                .unwrap();
            }
            assert!(e.stats().flushes >= 3, "{:?}", e.stats());
            e.close().unwrap();
        }
        let e = Engine::open(dir.path(), o).unwrap();
        for i in 0..5_000u64 {
            let want = if i.is_multiple_of(3) {
                format!("v{i}-b")
            } else {
                format!("v{i}-a")
            };
            assert_eq!(value(&e, &format!("k{i}")).unwrap(), want.as_bytes());
        }
    }

    #[test]
    fn crash_after_acknowledgement_loses_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let o = EngineOptions {
            sync: SyncMode::Always,
            ..opts()
        };
        {
            let e = Engine::open(dir.path(), o.clone()).unwrap();
            for i in 0..200u64 {
                e.put(Record::put(format!("k{i}"), "v", ts(i))).unwrap();
            }
            // Dropped without close(): no flush, exactly like a killed process.
        }
        let e = Engine::open(dir.path(), o).unwrap();
        assert!((0..200).all(|i| value(&e, &format!("k{i}")).is_some()));
        assert_eq!(
            wal::list_segments(&dir.path().join("wal")).unwrap().len(),
            1
        );
    }

    #[test]
    fn torn_wal_record_is_ignored_on_recovery() {
        let dir = tempfile::tempdir().unwrap();
        {
            let e = Engine::open(dir.path(), opts()).unwrap();
            for i in 0..10u64 {
                e.put(Record::put(format!("k{i}"), "v", ts(i))).unwrap();
            }
        }
        let wal_dir = dir.path().join("wal");
        let seg = wal::segment_path(
            &wal_dir,
            *wal::list_segments(&wal_dir).unwrap().last().unwrap(),
        );
        let len = std::fs::metadata(&seg).unwrap().len();
        File::options()
            .write(true)
            .open(&seg)
            .unwrap()
            .set_len(len - 2)
            .unwrap();
        let e = Engine::open(dir.path(), opts()).unwrap();
        assert_eq!(
            (0..10)
                .filter(|i| value(&e, &format!("k{i}")).is_some())
                .count(),
            9
        );
    }

    #[test]
    fn corrupt_sstable_stops_startup_naming_the_file() {
        let dir = tempfile::tempdir().unwrap();
        {
            let e = Engine::open(dir.path(), opts()).unwrap();
            for i in 0..1_000u64 {
                e.put(Record::put(format!("k{i}"), "some value", ts(i)))
                    .unwrap();
            }
            e.close().unwrap();
        }
        let sst = std::fs::read_dir(dir.path().join("sst"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let mut data = std::fs::read(&sst).unwrap();
        data[500] ^= 0x10;
        std::fs::write(&sst, data).unwrap();
        let err = Engine::open(dir.path(), opts()).unwrap_err();
        assert!(
            err.to_string().contains(&sst.display().to_string()),
            "{err}"
        );
    }

    #[test]
    fn second_process_cannot_open_the_same_directory() {
        let dir = tempfile::tempdir().unwrap();
        let _e = Engine::open(dir.path(), opts()).unwrap();
        assert!(matches!(
            Engine::open(dir.path(), opts()),
            Err(StorageError::Locked(_))
        ));
    }

    #[test]
    fn orphan_files_from_a_crashed_flush_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        drop(Engine::open(dir.path(), opts()).unwrap());
        std::fs::write(dir.path().join("sst/000099.sst"), b"garbage").unwrap();
        std::fs::write(dir.path().join("sst/000100.sst.tmp"), b"garbage").unwrap();
        let _e = Engine::open(dir.path(), opts()).unwrap();
        assert!(!dir.path().join("sst/000099.sst").exists());
        assert!(!dir.path().join("sst/000100.sst.tmp").exists());
    }

    #[test]
    fn older_versions_in_newer_files_do_not_win() {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(dir.path(), opts()).unwrap();
        e.put(Record::put("k", "newest", ts(100))).unwrap();
        e.flush().unwrap();
        e.put(Record::put("k", "older", ts(50))).unwrap(); // e.g. a late hint
        e.flush().unwrap();
        e.put(Record::put("k", "oldest", ts(10))).unwrap();
        assert_eq!(value(&e, "k").unwrap(), b"newest");
        e.flush().unwrap();
        assert_eq!(value(&e, "k").unwrap(), b"newest");
    }

    #[test]
    fn missing_keys_mostly_skip_sstables() {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(dir.path(), opts()).unwrap();
        for f in 0..5u64 {
            for i in 0..500u64 {
                e.put(Record::put(format!("f{f}-k{i}"), "v", ts(f * 1000 + i)))
                    .unwrap();
            }
            e.flush().unwrap();
        }
        let before = e.stats();
        for i in 0..200 {
            assert_eq!(e.get(format!("never-{i}").as_bytes()).unwrap(), None);
        }
        let after = e.stats();
        let skips = after.bloom_skips - before.bloom_skips;
        let reads = after.sstable_reads - before.sstable_reads;
        assert_eq!(skips + reads, 1_000);
        assert!(reads < 50, "{reads} of 1000 table probes read a block");
    }

    #[test]
    fn compaction_keeps_latest_values_and_reduces_files() {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(dir.path(), opts()).unwrap();
        for round in 0..4u64 {
            for i in 0..300u64 {
                e.put(Record::put(
                    format!("k{i}"),
                    format!("r{round}"),
                    ts(round * 1000 + i),
                ))
                .unwrap();
            }
            e.flush().unwrap();
        }
        assert_eq!(e.stats().sstables, 4);
        assert!(e.stats().disk_bytes > 0);
        e.maybe_compact().unwrap();
        assert_eq!(e.stats().sstables, 1);
        assert!((0..300).all(|i| value(&e, &format!("k{i}")).unwrap() == b"r3"));
        drop(e);
        let e = Engine::open(dir.path(), opts()).unwrap();
        assert_eq!(e.stats().sstables, 1);
        assert!((0..300).all(|i| value(&e, &format!("k{i}")).unwrap() == b"r3"));
    }

    #[test]
    fn tombstones_are_purged_only_after_the_grace_period() {
        let dir = tempfile::tempdir().unwrap();
        let clock = ManualClock::new(1_000_000);
        let o = EngineOptions {
            gc_grace: Duration::from_secs(10),
            clock: clock.clone(),
            ..opts()
        };
        let e = Engine::open(dir.path(), o).unwrap();
        e.put(Record::put("old", "v", ts(1_000_000))).unwrap();
        e.put(Record::put("recent", "v", ts(1_000_000))).unwrap();
        e.flush().unwrap();
        e.put(Record::tombstone("old", ts(1_000_100))).unwrap();
        clock.advance(20_000);
        e.put(Record::tombstone("recent", ts(1_020_000))).unwrap();
        clock.advance(5_000);
        let stats = e.compact().unwrap();
        assert_eq!(stats.tombstones_purged, 1);
        assert_eq!(value(&e, "old"), None);
        assert_eq!(
            e.get(b"old").unwrap(),
            None,
            "tombstone and the value it hid are gone"
        );
        assert!(
            e.get(b"recent").unwrap().unwrap().is_tombstone(),
            "recent tombstone is kept"
        );
    }

    #[test]
    fn purge_does_not_resurrect_data_in_another_table() {
        let dir = tempfile::tempdir().unwrap();
        let clock = ManualClock::new(1_000_000);
        let o = EngineOptions {
            gc_grace: Duration::from_secs(10),
            clock: clock.clone(),
            compaction_threshold: 2,
            ..opts()
        };
        let e = Engine::open(dir.path(), o).unwrap();
        // A large old table holding the value, in a different size tier.
        for i in 0..20_000u64 {
            e.put(Record::put(
                format!("filler{i}"),
                vec![b'x'; 100],
                ts(1_000_000),
            ))
            .unwrap();
        }
        e.put(Record::put("k", "old value", ts(1_000_000))).unwrap();
        e.flush().unwrap();
        // Two small tables; the tombstone sits in one of them.
        e.put(Record::tombstone("k", ts(1_000_001))).unwrap();
        e.flush().unwrap();
        e.put(Record::put("other", "v", ts(1_000_002))).unwrap();
        e.flush().unwrap();
        clock.advance(60_000);
        e.maybe_compact().unwrap();
        assert_eq!(
            e.stats().sstables,
            2,
            "only the two small tables were merged"
        );
        assert_eq!(value(&e, "k"), None, "the old value must stay deleted");
    }

    #[test]
    fn cleanup_filter_drops_unowned_records() {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(dir.path(), opts()).unwrap();
        for i in 0..1_000u64 {
            e.put(Record::put(format!("k{i}"), "v", ts(i))).unwrap();
        }
        let half = u64::MAX / 2;
        let stats = e.compact_with_filter(&|t| t <= half).unwrap();
        assert!(stats.filtered > 300 && stats.filtered < 700, "{stats:?}");
        for i in 0..1_000u64 {
            let key = format!("k{i}");
            assert_eq!(value(&e, &key).is_some(), token(key.as_bytes()) <= half);
        }
    }

    #[test]
    fn scan_range_returns_newest_versions_in_range() {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(dir.path(), opts()).unwrap();
        for i in 0..2_000u64 {
            e.put(Record::put(format!("k{i}"), "a", ts(i))).unwrap();
        }
        e.flush().unwrap();
        for i in (0..2_000u64).step_by(2) {
            e.put(Record::put(format!("k{i}"), "b", ts(10_000 + i)))
                .unwrap();
        }
        let range = TokenRange::new(u64::MAX - u64::MAX / 4, u64::MAX / 4);
        let got = e.scan_range(range).unwrap();
        let expected: Vec<u64> = (0..2_000u64)
            .filter(|i| range.contains(token(format!("k{i}").as_bytes())))
            .collect();
        assert_eq!(got.len(), expected.len());
        for r in &got {
            assert!(range.contains(token(&r.key)));
            let i: u64 = std::str::from_utf8(&r.key[1..]).unwrap().parse().unwrap();
            assert_eq!(
                r.value.as_deref().unwrap(),
                if i.is_multiple_of(2) { b"b" } else { b"a" }
            );
        }
        assert_eq!(e.scan_range(TokenRange::FULL).unwrap().len(), 2_000);
    }

    /// Reads `[lo, hi]` page by page, continuing after the last record of each page.
    fn pages(e: &Engine, lo: u64, hi: u64, limit: usize, max_bytes: usize) -> Vec<Record> {
        let (mut out, mut pos, mut after) = (Vec::new(), lo, None::<Vec<u8>>);
        loop {
            let page = e
                .scan_page(pos, hi, after.as_deref(), limit, max_bytes)
                .unwrap();
            assert!(page.records.len() <= limit.max(1));
            assert!(!page.more || !page.records.is_empty());
            // Pages only move forward: a repeated record would also make this loop endless.
            if let (Some(first), Some(after)) = (page.records.first(), &after) {
                assert!(
                    (token(&first.key), &first.key) > (pos, after),
                    "a page went back"
                );
            }
            out.extend(page.records);
            if !page.more {
                return out;
            }
            let last = out.last().unwrap();
            (pos, after) = (token(&last.key), Some(last.key.clone()));
        }
    }

    #[test]
    fn zero_limits_still_make_progress() {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(dir.path(), opts()).unwrap();
        let mut keys = ["alpha", "beta", "gamma"];
        keys.sort_by_key(|k| (token(k.as_bytes()), *k));
        for k in keys {
            e.put(Record::put(k, "old", ts(1))).unwrap();
        }
        e.flush().unwrap();
        e.put(Record::put(keys[0], "new", ts(2))).unwrap();
        let page = e.scan_page(0, u64::MAX, None, 0, 0).unwrap();
        assert_eq!(page.records, vec![Record::put(keys[0], "new", ts(2))]);
        assert!(page.more);
        let all = pages(&e, 0, u64::MAX, 0, 0);
        let values: Vec<_> = all.iter().map(|r| r.value.as_deref().unwrap()).collect();
        assert_eq!(values, [&b"new"[..], b"old", b"old"]);
    }

    #[test]
    fn pages_cover_a_range() {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(dir.path(), opts()).unwrap();
        // Three SSTables and the memtable, each holding versions of the same keys: newer
        // values, deletes, and writes older than what a table already holds.
        for i in 0..600u64 {
            e.put(Record::put(
                format!("k{i}"),
                format!("v1-{i}"),
                ts(1_000 + i),
            ))
            .unwrap();
        }
        e.flush().unwrap();
        for i in (0..600u64).step_by(3) {
            e.put(Record::put(format!("k{i}"), "v2", ts(5_000 + i)))
                .unwrap();
        }
        e.flush().unwrap();
        for i in (0..600u64).step_by(5) {
            e.put(Record::tombstone(format!("k{i}"), ts(6_000 + i)))
                .unwrap();
            e.put(Record::put(format!("k{}", i + 1), "old", ts(i)))
                .unwrap();
        }
        e.flush().unwrap();
        for i in (0..700u64).step_by(7) {
            e.put(Record::put(format!("k{i}"), "memtable", ts(9_000 + i)))
                .unwrap();
            e.put(Record::put(format!("k{}", i + 2), vec![b'x'; 200], ts(i)))
                .unwrap();
        }
        // Freeze that memtable the way a flush does before it writes the table, so it is the
        // immutable memtable, and write a fourth layer into the new active one.
        {
            let mut state = e.inner.state.write().unwrap();
            let frozen = std::mem::replace(&mut state.active, Arc::new(Memtable::new()));
            state.immutable = Some(frozen);
        }
        for i in (0..600u64).step_by(11) {
            e.put(Record::put(format!("k{i}"), "active", ts(12_000 + i)))
                .unwrap();
            e.put(Record::put(format!("k{}", i + 3), "stale", ts(i)))
                .unwrap();
        }
        e.put(Record::tombstone("k14", ts(20_000))).unwrap();
        assert!(e.inner.state.read().unwrap().immutable.is_some());
        assert_eq!(e.stats().sstables, 3);
        let one = token(b"k42");
        let intervals = [
            (0, u64::MAX),
            (u64::MAX / 3, u64::MAX / 3 * 2),
            (one, one),
            (u64::MAX - 5, u64::MAX),
        ];
        for (lo, hi) in intervals {
            let expected = e
                .scan_range(TokenRange::new(lo.wrapping_sub(1), hi))
                .unwrap();
            for (limit, max_bytes) in [(1, usize::MAX), (7, usize::MAX), (1_000, 64), (0, 1)] {
                let got = pages(&e, lo, hi, limit, max_bytes);
                assert_eq!(
                    got, expected,
                    "[{lo}, {hi}] limit {limit}, {max_bytes} bytes"
                );
            }
        }
        // The full ring: every key once, the newest version of each.
        let all = pages(&e, 0, u64::MAX, 13, usize::MAX);
        // 600 keys, plus k602..k693 and k604..k695 (every seventh) only in the memtable.
        assert_eq!(all.len(), 628);
        let position = |r: &Record| (token(&r.key), r.key.clone());
        assert!(all.windows(2).all(|w| position(&w[0]) < position(&w[1])));
        let find = |k: &str| all.iter().find(|r| r.key == k.as_bytes()).unwrap().clone();
        assert!(find("k5").is_tombstone());
        assert_eq!(find("k6").value.unwrap(), b"v2");
        assert_eq!(find("k7").value.unwrap(), b"memtable");
        // The active memtable's newer versions and deletes win over the immutable one's.
        assert_eq!(find("k11").value.unwrap(), b"active");
        assert_eq!(find("k77").value.unwrap(), b"active");
        assert!(find("k14").is_tombstone());
        // Older writes in either memtable lose to the SSTables' versions.
        assert_eq!(find("k1").value.unwrap(), b"v1-1");
        assert_eq!(find("k2").value.unwrap(), b"v1-2");
        assert_eq!(find("k3").value.unwrap(), b"v2");
        assert_eq!(find("k604").value.unwrap(), vec![b'x'; 200]);
        assert_eq!(
            e.scan_page(10, 9, None, 10, 10).unwrap(),
            ScanPage::default()
        );
    }

    #[test]
    fn background_flush_and_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let o = EngineOptions {
            background: true,
            memtable_bytes: 16 * 1024,
            ..opts()
        };
        let e = Engine::open(dir.path(), o).unwrap();
        for i in 0..5_000u64 {
            e.put(Record::put(format!("k{}", i % 500), format!("v{i}"), ts(i)))
                .unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while e.stats().compactions == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(e.stats().compactions > 0, "{:?}", e.stats());
        for i in 4_500..5_000u64 {
            assert_eq!(
                value(&e, &format!("k{}", i % 500)).unwrap(),
                format!("v{i}").as_bytes()
            );
        }
        e.close().unwrap();
        assert!(matches!(e.get(b"k1"), Err(StorageError::Closed)));
    }

    /// Everything a snapshot directory returns, merged.
    fn read_snapshot(dir: &Path) -> Vec<Record> {
        let tables = crate::snapshot::open_tables(dir).unwrap();
        crate::snapshot::merge_newest(&tables)
            .collect::<Result<Vec<_>>>()
            .unwrap()
    }

    /// The newest version of each key, in `(token, key)` order.
    fn newest(records: &[Record]) -> Vec<Record> {
        let mut map: BTreeMap<(u64, Vec<u8>), Record> = BTreeMap::new();
        for r in records {
            let k = (token(&r.key), r.key.clone());
            if map.get(&k).is_none_or(|old| old.ts < r.ts) {
                map.insert(k, r.clone());
            }
        }
        map.into_values().collect()
    }

    /// Writes 300 versions of 100 keys (every seventh a tombstone), flushing twice on the way,
    /// so the data ends up in two SSTables and the memtable.
    fn write_versions(e: &Engine, from: u64) -> Vec<Record> {
        let mut written = Vec::new();
        for i in from..from + 300 {
            let key = format!("key-{}", i % 100);
            let r = if i % 7 == 0 {
                Record::tombstone(key, ts(i))
            } else {
                Record::put(key, format!("v{i}"), ts(i))
            };
            e.put(r.clone()).unwrap();
            written.push(r);
            if i == from + 100 || i == from + 200 {
                e.flush().unwrap();
            }
        }
        written
    }

    #[test]
    fn snapshot_holds_every_acknowledged_write() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(dir.path().join("data"), opts()).unwrap();
        let written = write_versions(&e, 1);
        assert!(
            e.stats().memtable_bytes > 0,
            "the last writes are only in the memtable"
        );
        let snap = dir.path().join("snap");
        let files = e.snapshot(&snap).unwrap();
        assert_eq!(files[0].path, "MANIFEST");
        let ssts = &files[1..];
        assert_eq!(
            ssts.len(),
            3,
            "two flushes and the snapshot's own: {files:?}"
        );
        for f in ssts {
            let linked = std::fs::metadata(snap.join(&f.path)).unwrap();
            let live = std::fs::metadata(dir.path().join("data").join(&f.path)).unwrap();
            assert_eq!(linked.ino(), live.ino(), "{} is a hard link", f.path);
            assert_eq!(linked.len(), f.bytes);
        }
        let listed: Vec<&str> = ssts.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            crate::snapshot::table_files(&snap).unwrap(),
            listed,
            "the MANIFEST names exactly the listed SSTables"
        );
        let got = read_snapshot(&snap);
        let want = newest(&written);
        assert!(want.iter().any(|r| r.is_tombstone()));
        assert_eq!(got.len(), 100);
        assert_eq!(got, want);
        // The snapshot is a valid engine directory.
        let copy = Engine::open(&snap, opts()).unwrap();
        assert_eq!(copy.get(b"key-5").unwrap(), e.get(b"key-5").unwrap());
    }

    #[test]
    fn snapshot_outlives_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(dir.path().join("data"), opts()).unwrap();
        let before = write_versions(&e, 1);
        let snap = dir.path().join("snap");
        let files = e.snapshot(&snap).unwrap();
        // More writes, new keys and overwrites, then merge everything: the files the snapshot
        // was taken from are deleted.
        write_versions(&e, 1_000);
        for i in 0..50 {
            e.put(Record::put(format!("new-{i}"), "x", ts(5_000 + i)))
                .unwrap();
        }
        e.compact().unwrap();
        assert_eq!(e.stats().sstables, 1);
        for f in &files[1..] {
            assert!(
                !dir.path().join("data").join(&f.path).exists(),
                "{} was compacted away",
                f.path
            );
        }
        assert_eq!(read_snapshot(&snap), newest(&before));
    }

    #[test]
    fn snapshot_into_an_existing_directory_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(dir.path().join("data"), opts()).unwrap();
        e.put(Record::put("k", "v", ts(1))).unwrap();
        let snap = dir.path().join("snap");
        std::fs::create_dir(&snap).unwrap();
        std::fs::write(snap.join("keep"), "mine").unwrap();
        let err = e.snapshot(&snap).unwrap_err();
        assert!(
            matches!(&err, StorageError::Io(io) if io.kind() == std::io::ErrorKind::AlreadyExists),
            "{err}"
        );
        let names: Vec<_> = std::fs::read_dir(&snap)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["keep"]);
        assert_eq!(std::fs::read(snap.join("keep")).unwrap(), b"mine");
        assert_eq!(
            e.stats().flushes,
            0,
            "nothing was flushed for a refused snapshot"
        );
    }

    #[test]
    fn merged_snapshots_keep_the_newest_version() {
        let dir = tempfile::tempdir().unwrap();
        // Two "replicas" that saw different versions of the same keys.
        let a = Engine::open(dir.path().join("a"), opts()).unwrap();
        let b = Engine::open(dir.path().join("b"), opts()).unwrap();
        let mut all = write_versions(&a, 1);
        for i in 0..100u64 {
            let key = format!("key-{i}");
            let r = match i % 3 {
                0 => Record::tombstone(key, ts(10_000 + i)),
                1 => Record::put(key, format!("b{i}"), ts(10_000 + i)),
                _ => Record::put(key, "older", ts(0)),
            };
            b.put(r.clone()).unwrap();
            all.push(r);
        }
        a.snapshot(&dir.path().join("snap-a")).unwrap();
        b.snapshot(&dir.path().join("snap-b")).unwrap();
        let mut tables = crate::snapshot::open_tables(&dir.path().join("snap-a")).unwrap();
        tables.extend(crate::snapshot::open_tables(&dir.path().join("snap-b")).unwrap());
        let got: Vec<Record> = crate::snapshot::merge_newest(&tables)
            .collect::<Result<_>>()
            .unwrap();
        assert_eq!(got.len(), 100, "each key once");
        assert_eq!(got, newest(&all));
        let keys: Vec<_> = got.iter().map(|r| (token(&r.key), r.key.clone())).collect();
        assert!(
            keys.windows(2).all(|w| w[0] < w[1]),
            "in (token, key) order"
        );
        assert!(got.iter().filter(|r| r.is_tombstone()).count() >= 30);
        assert!(
            got.iter()
                .any(|r| r.value.as_deref() == Some(b"b1".as_slice()))
        );
    }
}
