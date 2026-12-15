//! Anti-entropy repair, cleanup and the grace-period warning.

mod common;

use std::time::Duration;

use common::cluster::TestCluster;
use common::eventually;
use tidedb_types::{Record, Timestamp};

const DEADLINE: Duration = Duration::from_secs(20);

fn rf2(_: usize, c: &mut tidedb_node::Config) {
    c.replication_factor = tidedb_node::ring::Replication::Each(2);
}

/// Writes the same records straight into each node's storage (no coordination).
fn seed_identical(c: &TestCluster, nodes: &[usize], n: usize) {
    let records: Vec<Record> = (0..n)
        .map(|i| {
            Record::put(
                format!("key-{i}"),
                format!("value-{i}"),
                Timestamp::new(1_000 + i as u64, 0, 1),
            )
        })
        .collect();
    for &i in nodes {
        c.node(i).storage.put_batch(records.clone()).unwrap();
    }
}

#[tokio::test]
async fn identical_replicas_transfer_nothing() {
    let c = TestCluster::start_with(2, rf2).await;
    seed_identical(&c, &[0, 1], 2_000);
    let r = c.client(0).post("/v1/admin/repair").await;
    assert_eq!(r.status, 202, "{}", r.text());
    let report = r.json();
    assert!(report["ranges_compared"].as_u64().unwrap() > 0);
    assert_eq!(report["ranges_in_sync"], report["ranges_compared"]);
    assert_eq!(report["records_transferred"], 0);
    assert_eq!(report["errors"], 0);
    c.shutdown().await;
}

#[tokio::test]
async fn one_differing_key_is_repaired_with_a_tiny_transfer() {
    let c = TestCluster::start_with(2, rf2).await;
    seed_identical(&c, &[0, 1], 10_000);
    // Node 0 has a newer version of key-17; node 1 has a newer version of key-4242.
    c.node(0)
        .storage
        .put(Record::put(
            "key-17",
            "newer-on-0",
            Timestamp::new(50_000, 0, 1),
        ))
        .unwrap();
    c.node(1)
        .storage
        .put(Record::put(
            "key-4242",
            "newer-on-1",
            Timestamp::new(50_000, 0, 2),
        ))
        .unwrap();
    let report = c.client(0).post("/v1/admin/repair").await.json();
    let transferred = report["records_transferred"].as_u64().unwrap();
    assert!(transferred >= 2, "{report}");
    assert!(
        transferred < 100,
        "{transferred} records moved; repair should send under 1% of 10,000"
    );
    assert_eq!(
        c.local_value(1, "key-17").as_deref(),
        Some(&b"newer-on-0"[..]),
        "pushed to the peer"
    );
    assert_eq!(
        c.local_value(0, "key-4242").as_deref(),
        Some(&b"newer-on-1"[..]),
        "pulled from the peer"
    );
    let again = c.client(0).post("/v1/admin/repair").await.json();
    assert_eq!(again["records_transferred"], 0, "{again}");
    c.shutdown().await;
}

#[tokio::test]
async fn periodic_repair_fixes_a_write_whose_hint_was_lost() {
    let mut c = TestCluster::start_with(3, |_, cfg| cfg.repair_interval_secs = 1).await;
    c.crash(2).await;
    assert_eq!(c.client(0).put("k", "v", Some("quorum")).await.status, 200);
    c.node(0).hints.drop_target(c.id(2)); // the hint expired before delivery
    c.restart(2).await;
    assert_eq!(c.local_value(2, "k"), None);
    assert!(
        eventually(DEADLINE, || async {
            c.local_value(2, "k").as_deref() == Some(b"v")
        })
        .await,
        "the periodic repair should copy the missed write"
    );
    c.shutdown().await;
}

#[tokio::test]
async fn repair_delivers_a_missed_delete() {
    let mut c = TestCluster::start(3).await;
    assert_eq!(c.client(0).put("k", "old", Some("all")).await.status, 200);
    c.crash(2).await;
    assert_eq!(c.client(0).delete("k", Some("quorum")).await.status, 200);
    c.node(0).hints.drop_target(c.id(2));
    c.restart(2).await;
    assert_eq!(
        c.local_value(2, "k").as_deref(),
        Some(&b"old"[..]),
        "node 2 missed the delete"
    );
    let report = c.client(0).post("/v1/admin/repair").await.json();
    assert!(
        report["records_transferred"].as_u64().unwrap() >= 1,
        "{report}"
    );
    assert!(
        c.local_record(2, "k").unwrap().is_tombstone(),
        "node 2 now holds the tombstone"
    );
    assert_eq!(c.local_value(2, "k"), None);
    c.shutdown().await;
}

#[tokio::test]
async fn cleanup_after_a_join_drops_only_unowned_data() {
    let mut c = TestCluster::start(3).await;
    let keys: Vec<String> = (0..300).map(|i| format!("key-{i}")).collect();
    for k in &keys {
        assert_eq!(c.client(0).put(k, k.clone(), Some("all")).await.status, 200);
    }
    let new = c.add_node().await;
    assert!(c.wait_converged(DEADLINE).await);
    assert!(
        eventually(DEADLINE, || async {
            keys.iter()
                .filter(|k| c.replicas_of(k).contains(&new))
                .all(|k| c.local_value(new, k).is_some())
        })
        .await,
        "the new node should receive the keys it now replicates"
    );
    for i in 0..3 {
        let r = c.client(i).post("/v1/admin/cleanup").await;
        assert_eq!(r.status, 202, "{}", r.text());
        assert!(
            r.json()["records_removed"].as_u64().unwrap() > 0,
            "node {i} had data it no longer owns"
        );
    }
    for k in &keys {
        let replicas = c.replicas_of(k);
        for i in 0..4 {
            assert_eq!(
                c.local_value(i, k).is_some(),
                replicas.contains(&i),
                "{k} on node {i}"
            );
        }
        assert_eq!(c.client(1).get(k, Some("quorum")).await.body, k.as_bytes());
    }
    c.shutdown().await;
}

#[tokio::test]
async fn startup_warns_when_down_longer_than_the_grace_period() {
    let mut c = TestCluster::start_with(1, |_, cfg| cfg.gc_grace_secs = 60).await;
    assert!(c.node(0).warnings.lock().unwrap().is_empty());
    c.stop(0).await;
    let path = c.configs[0].data_dir.join("node.json");
    let mut id: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let last = id["last_seen_ms"].as_u64().unwrap();
    id["last_seen_ms"] = (last - 120_000).into();
    std::fs::write(&path, serde_json::to_vec(&id).unwrap()).unwrap();
    c.restart(0).await;
    let warnings = c.node(0).warnings.lock().unwrap().clone();
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("longer than the tombstone grace period")),
        "{warnings:?}"
    );
    c.shutdown().await;
}

#[tokio::test]
async fn repair_never_pushes_keys_to_a_node_that_does_not_replicate_them() {
    let c = TestCluster::start_with(3, rf2).await;
    seed_identical(&c, &[0], 1_000);
    // Compare the whole ring with node 1, although node 1 only replicates about two thirds of it.
    let node0 = c.node(0);
    let outcome = node0
        .repair_range(tidedb_types::TokenRange::FULL, c.id(1))
        .await
        .unwrap();
    assert!(outcome.pushed > 0);
    for i in 0..1_000 {
        let k = format!("key-{i}");
        assert_eq!(
            c.local_value(1, &k).is_some(),
            c.replicas_of(&k).contains(&1),
            "{k}"
        );
    }
    c.shutdown().await;
}
