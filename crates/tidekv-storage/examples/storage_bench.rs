//! Storage engine micro-benchmark: concurrent writes, then random reads, on one node.
//!
//! ```bash
//! cargo run --release -p tidekv-storage --example storage_bench -- \
//!     [--records 200000] [--value-size 100] [--threads 8] [--sync always|interval|off]
//! ```
//!
//! `--sync always` fsyncs before every acknowledgement (group commit batches concurrent
//! writers); `interval` fsyncs every 100 ms; `off` never fsyncs.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tidekv_storage::{Engine, EngineOptions, SyncMode};
use tidekv_types::{Record, Timestamp};

fn arg<T: std::str::FromStr>(name: &str, default: T) -> T {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(|v| v.parse().unwrap_or_else(|_| panic!("bad value for {name}")))
        .unwrap_or(default)
}

fn main() {
    let records: u64 = arg("--records", 200_000);
    let value_size: usize = arg("--value-size", 100);
    let threads: u64 = arg("--threads", 8);
    let sync: String = arg("--sync", "always".to_string());
    let (sync_mode, fsync) = match sync.as_str() {
        "always" => (SyncMode::Always, true),
        "interval" => (SyncMode::Interval(Duration::from_millis(100)), true),
        "off" => (SyncMode::Interval(Duration::from_millis(100)), false),
        other => panic!("unknown --sync {other}"),
    };
    let dir = tempfile::tempdir().expect("temp dir");
    let engine = Arc::new(
        Engine::open(
            dir.path(),
            EngineOptions {
                sync: sync_mode,
                fsync,
                ..Default::default()
            },
        )
        .expect("open engine"),
    );
    println!("records={records} value_size={value_size} threads={threads} sync={sync}");

    let value = vec![b'x'; value_size];
    let started = Instant::now();
    let handles: Vec<_> = (0..threads)
        .map(|t| {
            let engine = engine.clone();
            let value = value.clone();
            std::thread::spawn(move || {
                for i in (t..records).step_by(threads as usize) {
                    let key = format!("key-{i:010}");
                    engine
                        .put(Record::put(key, value.clone(), Timestamp::new(i + 1, 0, 1)))
                        .unwrap();
                }
            })
        })
        .collect();
    handles.into_iter().for_each(|h| h.join().unwrap());
    let write_secs = started.elapsed().as_secs_f64();
    println!(
        "writes: {:>10.0} ops/s  ({records} in {write_secs:.2}s)",
        records as f64 / write_secs
    );

    // Let background flushes and compactions settle before measuring reads.
    std::thread::sleep(Duration::from_millis(500));
    let started = Instant::now();
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let reads = records.min(100_000);
    for _ in 0..reads {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let key = format!("key-{:010}", state % records);
        assert!(engine.get_value(key.as_bytes()).unwrap().is_some());
    }
    let read_secs = started.elapsed().as_secs_f64();
    println!(
        "reads:  {:>10.0} ops/s  ({reads} random reads in {read_secs:.2}s)",
        reads as f64 / read_secs
    );
    let stats = engine.stats();
    println!(
        "sstables={} flushes={} compactions={} bloom_skips={} sstable_reads={}",
        stats.sstables, stats.flushes, stats.compactions, stats.bloom_skips, stats.sstable_reads
    );
    let mut sizes: Vec<u64> = std::fs::read_dir(dir.path().join("sst"))
        .unwrap()
        .filter_map(|e| e.ok()?.metadata().ok().map(|m| m.len() / 1024))
        .collect();
    sizes.sort_unstable();
    println!("sstable sizes (KiB): {sizes:?}");
    engine.close().unwrap();
}
