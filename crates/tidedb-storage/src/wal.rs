//! Write-ahead log (WAL).
//!
//! Every write is appended here before it is acknowledged, so it survives a crash even
//! though it is otherwise only in memory. The log is split into segments: a new segment
//! starts each time the memtable is frozen, and a segment is deleted once its data is
//! safely in an SSTable.
//!
//! **Group commit.** `fsync` (forcing data onto the disk) is slow, and very slow on macOS.
//! A single writer thread therefore collects every write that is waiting, appends them all,
//! calls `fsync` once and then acknowledges all of them.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use tidedb_types::Record;

use crate::codec::{FrameEnd, decode_frames};

/// When the log is forced to disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncMode {
    /// Fsync before acknowledging every write (batched by group commit). Survives power loss.
    Always,
    /// Fsync on a timer. Survives a process crash; a power loss can lose the last interval.
    Interval(Duration),
}

/// Most bytes written in one group commit.
const MAX_BATCH: usize = 4 * 1024 * 1024;

type Reply = SyncSender<io::Result<()>>;

enum Cmd {
    Append(Vec<u8>, Reply),
    Rotate(u64, Reply),
    Sync(Reply),
    Close(Reply),
}

pub fn segment_path(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("{id:06}.log"))
}

/// IDs of the segments in `dir`, oldest first.
pub fn list_segments(dir: &Path) -> io::Result<Vec<u64>> {
    let mut ids: Vec<u64> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str()?.strip_suffix(".log")?.parse().ok())
        .collect();
    ids.sort_unstable();
    Ok(ids)
}

/// Reads every complete record of a segment. Stops at the first torn or corrupt frame.
pub fn replay(path: &Path) -> io::Result<(Vec<Record>, FrameEnd)> {
    let data = std::fs::read(path)?;
    let (frames, mut end) = decode_frames(&data);
    let mut records = Vec::with_capacity(frames.len());
    for frame in frames {
        match postcard::from_bytes(frame) {
            Ok(r) => records.push(r),
            Err(_) => {
                end = FrameEnd::Corrupt;
                break;
            }
        }
    }
    Ok((records, end))
}

/// Handle to the log writer thread.
pub struct Wal {
    tx: Mutex<Option<Sender<Cmd>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Wal {
    /// Creates segment `id` in `dir` and starts the writer thread.
    ///
    /// With `fsync` off nothing is ever forced to disk (tests and throwaway clusters only).
    pub fn open(dir: &Path, id: u64, mode: SyncMode, fsync: bool) -> io::Result<Self> {
        let file = create_segment(dir, id, fsync)?;
        let (tx, rx) = mpsc::channel();
        let dir = dir.to_path_buf();
        let thread = std::thread::Builder::new()
            .name("tidedb-wal".into())
            .spawn(move || writer_loop(dir, file, mode, fsync, rx))?;
        Ok(Self {
            tx: Mutex::new(Some(tx)),
            thread: Mutex::new(Some(thread)),
        })
    }

    fn call(&self, make: impl FnOnce(Reply) -> Cmd) -> io::Result<()> {
        let (reply, wait) = mpsc::sync_channel(1);
        let sent = match self.tx.lock().unwrap().as_ref() {
            Some(tx) => tx.send(make(reply)).is_ok(),
            None => false,
        };
        if !sent {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "write-ahead log is closed",
            ));
        }
        wait.recv().unwrap_or_else(|_| {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "write-ahead log writer stopped",
            ))
        })
    }

    /// Appends an encoded frame. Returns once it is durable according to the sync mode.
    pub fn append(&self, frame: Vec<u8>) -> io::Result<()> {
        self.call(|r| Cmd::Append(frame, r))
    }

    /// Syncs the current segment and switches to a new segment `id`.
    pub fn rotate(&self, id: u64) -> io::Result<()> {
        self.call(|r| Cmd::Rotate(id, r))
    }

    pub fn sync(&self) -> io::Result<()> {
        self.call(Cmd::Sync)
    }

    /// Syncs and stops the writer thread.
    pub fn close(&self) -> io::Result<()> {
        let result = self.call(Cmd::Close);
        self.stop();
        result
    }

    /// Stops the writer thread without syncing (what a crash would do).
    fn stop(&self) {
        self.tx.lock().unwrap().take();
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join();
        }
    }
}

impl Drop for Wal {
    fn drop(&mut self) {
        self.stop();
    }
}

fn create_segment(dir: &Path, id: u64, fsync: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .create_new(true)
        .append(true)
        .open(segment_path(dir, id))?;
    crate::sync_dir(dir, fsync)?;
    Ok(file)
}

fn copy_err(e: &io::Error) -> io::Error {
    io::Error::new(e.kind(), e.to_string())
}

/// In `Interval` mode a separate thread fsyncs the current segment on a timer, so writers
/// never wait for a sync.
fn spawn_syncer(
    current: Arc<Mutex<File>>,
    every: Duration,
    stop: Arc<AtomicBool>,
) -> io::Result<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("tidedb-wal-sync".into())
        .spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(every);
                let file = current.lock().unwrap().try_clone();
                if let Err(e) = file.and_then(|f| f.sync_data()) {
                    tracing::error!(error = %e, "write-ahead log sync failed");
                }
            }
        })
}

fn writer_loop(dir: PathBuf, mut file: File, mode: SyncMode, fsync: bool, rx: Receiver<Cmd>) {
    let current = Arc::new(Mutex::new(file.try_clone().expect("clone WAL file handle")));
    let stop = Arc::new(AtomicBool::new(false));
    let syncer = match mode {
        SyncMode::Interval(every) if fsync => {
            spawn_syncer(current.clone(), every, stop.clone()).ok()
        }
        _ => None,
    };
    let mut pending: Option<Cmd> = None;
    loop {
        let cmd = match pending.take() {
            Some(cmd) => cmd,
            None => match rx.recv() {
                Ok(cmd) => cmd,
                Err(_) => break,
            },
        };
        match cmd {
            Cmd::Append(mut batch, reply) => {
                let mut replies = vec![reply];
                while batch.len() < MAX_BATCH {
                    match rx.try_recv() {
                        Ok(Cmd::Append(frame, reply)) => {
                            batch.extend_from_slice(&frame);
                            replies.push(reply);
                        }
                        Ok(other) => {
                            pending = Some(other);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                let result = file.write_all(&batch).and_then(|_| match mode {
                    SyncMode::Always => crate::sync_file(&file, fsync),
                    SyncMode::Interval(_) => Ok(()),
                });
                for reply in replies {
                    let _ = reply.send(result.as_ref().map(|_| ()).map_err(copy_err));
                }
            }
            Cmd::Rotate(id, reply) => {
                let result =
                    crate::sync_file(&file, fsync).and_then(|_| create_segment(&dir, id, fsync));
                let _ = reply.send(match result {
                    Ok(new_file) => {
                        file = new_file;
                        if let Ok(clone) = file.try_clone() {
                            *current.lock().unwrap() = clone;
                        }
                        Ok(())
                    }
                    Err(e) => Err(e),
                });
            }
            Cmd::Sync(reply) => {
                let _ = reply.send(crate::sync_file(&file, fsync));
            }
            Cmd::Close(reply) => {
                let _ = reply.send(crate::sync_file(&file, fsync));
                break;
            }
        }
    }
    stop.store(true, Ordering::SeqCst);
    if let Some(t) = syncer {
        let _ = t.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::record_frame;
    use tidedb_types::Timestamp;

    fn rec(i: u64) -> Record {
        Record::put(format!("k{i}"), format!("v{i}"), Timestamp::new(i, 0, 0))
    }

    #[test]
    fn append_replay_and_rotate() {
        let dir = tempfile::tempdir().unwrap();
        let wal = Wal::open(dir.path(), 1, SyncMode::Always, true).unwrap();
        for i in 0..10 {
            wal.append(record_frame(&rec(i))).unwrap();
        }
        wal.rotate(2).unwrap();
        wal.append(record_frame(&rec(10))).unwrap();
        wal.close().unwrap();
        assert_eq!(list_segments(dir.path()).unwrap(), vec![1, 2]);
        let (first, end) = replay(&segment_path(dir.path(), 1)).unwrap();
        assert_eq!(first, (0..10).map(rec).collect::<Vec<_>>());
        assert_eq!(end, FrameEnd::Clean);
        assert_eq!(
            replay(&segment_path(dir.path(), 2)).unwrap().0,
            vec![rec(10)]
        );
    }

    #[test]
    fn concurrent_appends_are_all_durable() {
        let dir = tempfile::tempdir().unwrap();
        let wal = std::sync::Arc::new(Wal::open(dir.path(), 1, SyncMode::Always, true).unwrap());
        let handles: Vec<_> = (0..8)
            .map(|t| {
                let wal = wal.clone();
                std::thread::spawn(move || {
                    for i in 0..50 {
                        wal.append(record_frame(&rec(t * 1000 + i))).unwrap();
                    }
                })
            })
            .collect();
        handles.into_iter().for_each(|h| h.join().unwrap());
        wal.close().unwrap();
        assert_eq!(replay(&segment_path(dir.path(), 1)).unwrap().0.len(), 400);
    }

    #[test]
    fn truncated_tail_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let wal = Wal::open(
            dir.path(),
            1,
            SyncMode::Interval(Duration::from_millis(5)),
            true,
        )
        .unwrap();
        for i in 0..5 {
            wal.append(record_frame(&rec(i))).unwrap();
        }
        wal.close().unwrap();
        let path = segment_path(dir.path(), 1);
        let len = std::fs::metadata(&path).unwrap().len();
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(len - 3)
            .unwrap();
        let (records, end) = replay(&path).unwrap();
        assert_eq!(records, (0..4).map(rec).collect::<Vec<_>>());
        assert_eq!(end, FrameEnd::Torn);
    }

    #[test]
    fn corrupted_tail_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let wal = Wal::open(dir.path(), 1, SyncMode::Always, true).unwrap();
        for i in 0..5 {
            wal.append(record_frame(&rec(i))).unwrap();
        }
        wal.close().unwrap();
        let path = segment_path(dir.path(), 1);
        let mut data = std::fs::read(&path).unwrap();
        let last = data.len() - 2;
        data[last] ^= 0x55;
        std::fs::write(&path, data).unwrap();
        let (records, end) = replay(&path).unwrap();
        assert_eq!(records.len(), 4);
        assert_eq!(end, FrameEnd::Corrupt);
    }
}
