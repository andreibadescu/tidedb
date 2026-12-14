//! Model-based property test: random operations are applied to the engine and to a plain
//! `BTreeMap` "model", and both must agree on every read, including across flushes,
//! compactions (with tombstone purging), clean restarts and simulated crashes.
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
    let mut live: Vec<Record> = engine.scan_range(TokenRange::FULL).unwrap();
    live.retain(|r| !r.is_tombstone());
    live.sort_by(|a, b| a.key.cmp(&b.key));
    let expected: Vec<Record> = model
        .values()
        .filter(|r| !r.is_tombstone())
        .cloned()
        .collect();
    assert_eq!(live, expected);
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
