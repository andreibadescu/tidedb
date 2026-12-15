//! Model-based property test: random operations are applied to the engine and to a plain
//! `BTreeMap` "model", and both must agree on every read, including across flushes,
//! compactions (with tombstone purging), clean restarts and simulated crashes. Reading the
//! whole ring page by page must give the same records as one full scan.
//!
//! Writes arrive out of order, but never older than the tombstone grace period. That is
//! the operating rule the grace period exists for: once a tombstone is older than the
//! grace period, no write older than it may still arrive. Under that rule, purging
//! tombstones must never change what a read returns.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use proptest::prelude::*;
use tidedb_storage::{Engine, EngineOptions, SyncMode};
use tidedb_types::{ManualClock, Record, Timestamp, TokenRange};

const GRACE_MS: u64 = 300;

#[derive(Debug, Clone)]
enum Op {
    /// `age` is how far behind the current clock the write's timestamp is (out-of-order arrival).
    Put {
        key: u8,
        value: Vec<u8>,
        age: u64,
    },
    Delete {
        key: u8,
        age: u64,
    },
    /// Advances the clock, ageing tombstones towards the purge threshold.
    Tick(u64),
    Flush,
    Compact,
    MaybeCompact,
    Restart,
    Crash,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        10 => (0u8..24, prop::collection::vec(any::<u8>(), 0..40), 0..GRACE_MS)
            .prop_map(|(key, value, age)| Op::Put { key, value, age }),
        4 => (0u8..24, 0..GRACE_MS).prop_map(|(key, age)| Op::Delete { key, age }),
        4 => (0u64..200).prop_map(Op::Tick),
        2 => Just(Op::Flush),
        1 => Just(Op::Compact),
        1 => Just(Op::MaybeCompact),
        1 => Just(Op::Restart),
        1 => Just(Op::Crash),
    ]
}

fn options(clock: &Arc<ManualClock>) -> EngineOptions {
    EngineOptions {
        background: false,
        memtable_bytes: 2 * 1024, // small, so puts trigger flushes on their own too
        compaction_threshold: 2,
        // No floor: tables of different sizes land in different tiers, so compactions often
        // leave some tables out, which is when tombstone purging needs the most care.
        min_tier_bytes: 0,
        sync: SyncMode::Interval(Duration::from_secs(1)),
        gc_grace: Duration::from_millis(GRACE_MS),
        clock: clock.clone(),
        // Process crashes keep data that reached the OS, so fsync is not needed to test the
        // logic, and skipping it keeps 256 cases fast.
        fsync: false,
    }
}

fn key(k: u8) -> Vec<u8> {
    format!("key-{k}").into_bytes()
}

fn check(engine: &Engine, model: &BTreeMap<Vec<u8>, Record>) {
    for k in 0..24u8 {
        let expected = model.get(&key(k)).and_then(|r| r.value.clone());
        assert_eq!(engine.get_value(&key(k)).unwrap(), expected, "key-{k}");
        if let Some(live) = model.get(&key(k)).filter(|r| !r.is_tombstone()) {
            assert_eq!(engine.get(&key(k)).unwrap().as_ref(), Some(live));
        }
    }
    let all = engine.scan_range(TokenRange::FULL).unwrap();
    // Reading the ring page by page, cut by count or by bytes, gives exactly the same records.
    for (limit, max_bytes) in [(1, usize::MAX), (3, usize::MAX), (100, 30), (2, 60)] {
        assert_eq!(
            pages(engine, limit, max_bytes),
            all,
            "limit {limit}, {max_bytes} bytes"
        );
    }
    let mut live = all;
    live.retain(|r| !r.is_tombstone());
    live.sort_by(|a, b| a.key.cmp(&b.key));
    let expected: Vec<Record> = model
        .values()
        .filter(|r| !r.is_tombstone())
        .cloned()
        .collect();
    assert_eq!(live, expected);
}

/// Every record of the ring, read with `scan_page` from the position after each page.
fn pages(engine: &Engine, limit: usize, max_bytes: usize) -> Vec<Record> {
    let (mut out, mut lo, mut after) = (Vec::new(), 0u64, None::<Vec<u8>>);
    loop {
        let page = engine
            .scan_page(lo, u64::MAX, after.as_deref(), limit, max_bytes)
            .unwrap();
        assert!(page.records.len() <= limit);
        // Pages only move forward: a repeated record would also make this loop endless.
        if let (Some(first), Some(after)) = (page.records.first(), &after) {
            let first = (tidedb_storage::token(&first.key), &first.key);
            assert!(first > (lo, after), "a page went back");
        }
        out.extend(page.records);
        if !page.more {
            return out;
        }
        let last = out.last().expect("a page that has more is not empty");
        (lo, after) = (tidedb_storage::token(&last.key), Some(last.key.clone()));
    }
}

fn run(dir: &Path, ops: Vec<Op>) {
    let clock = ManualClock::new(1_000_000);
    let mut engine = Some(Engine::open(dir, options(&clock)).unwrap());
    let mut model: BTreeMap<Vec<u8>, Record> = BTreeMap::new();
    for (i, op) in ops.into_iter().enumerate() {
        let e = engine.as_ref().unwrap();
        // The logical part is the operation index, so every timestamp is unique.
        let now = clock_now(&clock);
        let ts = |age: u64| Timestamp::new(now - age, i as u32, 1);
        let mut apply = |r: Record| {
            e.put(r.clone()).unwrap();
            match model.get(&r.key) {
                Some(existing) if existing.ts >= r.ts => {}
                _ => {
                    model.insert(r.key.clone(), r);
                }
            }
        };
        match op {
            Op::Put { key: k, value, age } => apply(Record::put(key(k), value, ts(age))),
            Op::Delete { key: k, age } => apply(Record::tombstone(key(k), ts(age))),
            Op::Tick(ms) => clock.advance(ms),
            Op::Flush => {
                e.flush().unwrap();
            }
            Op::Compact => {
                e.compact().unwrap();
            }
            Op::MaybeCompact => e.maybe_compact().unwrap(),
            Op::Restart => {
                engine.take().unwrap().close().unwrap();
                engine = Some(Engine::open(dir, options(&clock)).unwrap());
            }
            Op::Crash => {
                drop(engine.take());
                engine = Some(Engine::open(dir, options(&clock)).unwrap());
            }
        }
        check(engine.as_ref().unwrap(), &model);
    }
}

fn clock_now(clock: &ManualClock) -> u64 {
    use tidedb_types::Clock;
    clock.now_ms()
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    #[test]
    fn engine_matches_model(ops in prop::collection::vec(op(), 1..80)) {
        let dir = tempfile::tempdir().unwrap();
        run(dir.path(), ops);
    }
}
