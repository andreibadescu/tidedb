//! Several regions: copies per region, and writes that reach every region.

mod common;

use std::collections::BTreeSet;

use common::cluster::TestCluster;
use tidedb_node::{RunningNode, StartOptions};
use tidedb_types::{Record, Timestamp};

#[tokio::test]
async fn regions_reach_every_node() {
    let places = [
        ("eu", "a"),
        ("eu", "b"),
        ("eu", "c"),
        ("us", "a"),
        ("us", "b"),
    ];
    let c = TestCluster::start_with(5, |i, cfg| {
        cfg.region = places[i].0.into();
        cfg.zone = places[i].1.into();
        cfg.replication_factor = "eu=2,us=1".parse().unwrap();
    })
    .await;
    for observer in 0..5 {
        let status = c.client(observer).get_path("/v1/cluster").await.json();
        assert_eq!(status["replication"], "eu=2,us=1");
        assert_eq!(status["replication_factor"], 2);
        let members = status["members"].as_array().unwrap();
        assert_eq!(members.len(), 5);
        for m in members {
            let i = c.index_of(m["node_id"].as_str().unwrap().parse().unwrap());
            assert_eq!(
                (m["region"].as_str(), m["zone"].as_str()),
                (Some(places[i].0), Some(places[i].1)),
                "node {observer} sees {m}"
            );
        }
    }
    for k in (0..300).map(|i| format!("key-{i}")) {
        let lists: Vec<_> = (0..5)
            .map(|o| c.node(o).placement(k.as_bytes()).replicas)
            .collect();
        assert!(lists.iter().all(|l| *l == lists[0]), "{k}: {lists:?}");
        let held: Vec<(&str, &str)> = c.replicas_of(&k).into_iter().map(|i| places[i]).collect();
        let eu: BTreeSet<&str> = held.iter().filter(|p| p.0 == "eu").map(|p| p.1).collect();
        let us = held.iter().filter(|p| p.0 == "us").count();
        assert_eq!((held.len(), eu.len(), us), (3, 2, 1), "{k}: {held:?}");
    }
    c.shutdown().await;
}

#[tokio::test]
async fn mismatched_replication_lists_are_refused() {
    for (cluster, joiner, region) in [("eu=2,us=2", "eu=2,us=1", "eu"), ("eu=2,us=1", "3", "")] {
        let mut c = TestCluster::start_with(1, |_, cfg| {
            cfg.region = "eu".into();
            cfg.replication_factor = cluster.parse().unwrap();
        })
        .await;
        let mut cfg = c.new_config();
        cfg.region = region.into();
        cfg.replication_factor = joiner.parse().unwrap();
        let mut node = RunningNode::start(cfg, StartOptions::default())
            .await
            .unwrap();
        let err = node.wait_started().await.unwrap_err().to_string();
        assert!(
            err.contains("replication factor") && err.contains(cluster) && err.contains(joiner),
            "{err}"
        );
        node.shutdown().await.unwrap();
        assert_eq!(
            c.node(0).membership.snapshot().len(),
            1,
            "the refused node is not a member"
        );
        c.shutdown().await;
    }
}

#[tokio::test]
async fn repair_carries_writes_between_regions() {
    let places = [("eu", ""), ("eu", ""), ("us", ""), ("us", "")];
    let c = TestCluster::start_with(4, |i, cfg| {
        cfg.region = places[i].0.into();
        cfg.replication_factor = "2".parse().unwrap();
    })
    .await;
    // Records only on the eu nodes, as if every write to us had been lost with its hints.
    let records: Vec<Record> = (0..500)
        .map(|i| {
            Record::put(
                format!("key-{i}"),
                format!("value-{i}"),
                Timestamp::new(1_000 + i, 0, 1),
            )
        })
        .collect();
    for i in [0, 1] {
        c.node(i).storage.put_batch(records.clone()).unwrap();
    }
    assert!(c.local_record(2, "key-7").is_none());
    for i in [2, 3] {
        let r = c.client(i).post("/v1/admin/repair").await;
        assert_eq!(r.status, 202, "{}", r.text());
        assert_eq!(r.json()["errors"], 0, "{}", r.text());
    }
    for r in &records {
        let key = std::str::from_utf8(&r.key).unwrap();
        for i in [2, 3] {
            let held = c
                .local_record(i, key)
                .unwrap_or_else(|| panic!("{key} missing on node {i}"));
            assert_eq!(held.value, r.value, "{key} on node {i}");
        }
    }
    c.shutdown().await;
}
