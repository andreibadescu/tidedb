//! Zone-aware replicas: one copy of each key per zone, so losing a zone keeps every key.

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use common::cluster::TestCluster;
use common::eventually;

const DEADLINE: Duration = Duration::from_secs(60);
const ZONES: [&str; 6] = ["a", "a", "b", "b", "c", "c"];

async fn zoned_cluster() -> TestCluster {
    TestCluster::start_with(6, |i, cfg| cfg.zone = ZONES[i].into()).await
}

/// The zones of a replica list, as seen by node `observer`.
fn zones_of(c: &TestCluster, observer: usize, key: &str) -> BTreeSet<String> {
    let ring = c.node(observer).membership.current_ring();
    ring.replicas_for_key(key.as_bytes())
        .into_iter()
        .map(|id| ring.zone_of(id).to_string())
        .collect()
}

async fn write_keys(c: &TestCluster, keys: &[String], cl: &str, nodes: &[usize]) {
    for chunk in keys.chunks(50) {
        let writes = chunk.iter().enumerate().map(|(i, k)| {
            let client = c.client(nodes[i % nodes.len()]);
            async move { client.put(k, k.clone(), Some(cl)).await.status }
        });
        let statuses = futures::future::join_all(writes).await;
        assert!(statuses.iter().all(|s| *s == 200), "{statuses:?}");
    }
}

#[tokio::test]
async fn zones_reach_every_node() {
    let c = zoned_cluster().await;
    for observer in 0..6 {
        let status = c.client(observer).get_path("/v1/cluster").await.json();
        let members = status["members"].as_array().unwrap();
        assert_eq!(members.len(), 6);
        for m in members {
            let id = m["node_id"].as_str().unwrap();
            let i = c.index_of(id.parse().unwrap());
            assert_eq!(m["zone"], ZONES[i], "node {observer} sees {id}");
        }
    }
    let keys: Vec<String> = (0..500).map(|i| format!("key-{i}")).collect();
    for k in &keys {
        let lists: Vec<_> = (0..6)
            .map(|o| c.node(o).placement(k.as_bytes()).replicas)
            .collect();
        assert!(lists.iter().all(|l| *l == lists[0]), "{k}: {lists:?}");
        assert_eq!(zones_of(&c, 0, k).len(), 3, "{k}");
    }
    c.shutdown().await;
}

#[tokio::test]
async fn losing_a_zone_keeps_every_key_readable() {
    let mut c = zoned_cluster().await;
    let keys: Vec<String> = (0..300).map(|i| format!("key-{i}")).collect();
    write_keys(&c, &keys, "quorum", &[0, 1, 2, 3, 4, 5]).await;
    // Every key has one replica per zone, and all three replicas hold it.
    for k in &keys {
        let replicas = c.replicas_of(k);
        let zones: BTreeSet<&str> = replicas.iter().map(|i| ZONES[*i]).collect();
        assert_eq!(zones.len(), 3, "{k}: {replicas:?}");
        assert!(
            eventually(DEADLINE, || async {
                replicas.iter().all(|i| c.local_value(*i, k).is_some())
            })
            .await,
            "{k} not on every replica {replicas:?}"
        );
    }
    // Zone b fails.
    c.crash(2).await;
    c.crash(3).await;
    for observer in [0, 1, 4, 5] {
        assert!(
            eventually(DEADLINE, || async {
                [2, 3]
                    .iter()
                    .all(|s| c.status_seen_by(observer, *s).as_deref() == Some("down"))
            })
            .await
        );
    }
    let survivors = [0, 1, 4, 5];
    for (n, k) in keys.iter().enumerate() {
        let r = c
            .client(survivors[n % survivors.len()])
            .get(k, Some("quorum"))
            .await;
        assert_eq!((r.status, r.body.as_slice()), (200, k.as_bytes()), "{k}");
    }
    let more: Vec<String> = (0..60).map(|i| format!("after-{i}")).collect();
    write_keys(&c, &more, "quorum", &survivors).await;
    for k in &more {
        let r = c.client(0).get(k, Some("quorum")).await;
        assert_eq!((r.status, r.body.as_slice()), (200, k.as_bytes()), "{k}");
    }
    c.shutdown().await;
}

#[tokio::test]
async fn adding_a_zone_to_a_running_cluster() {
    let mut c = TestCluster::start(3).await;
    let keys: Vec<String> = (0..200).map(|i| format!("key-{i}")).collect();
    write_keys(&c, &keys, "all", &[0, 1, 2]).await;
    let new = c.add_node_with(|cfg| cfg.zone = "b".into()).await;
    assert!(c.wait_converged(DEADLINE).await);
    for k in &keys {
        // Zone b has one node, so it holds a copy of every key.
        assert!(c.replicas_of(k).contains(&new), "{k}");
        let zones = zones_of(&c, 1, k);
        assert_eq!(zones, BTreeSet::from([String::new(), "b".into()]), "{k}");
        let held = c.local_record(new, k).expect("streamed during the join");
        assert_eq!(held.value.as_deref(), Some(k.as_bytes()), "{k}");
    }
    c.crash(1).await;
    assert!(
        eventually(DEADLINE, || async {
            c.status_seen_by(0, 1).as_deref() == Some("down")
        })
        .await
    );
    for k in &keys {
        let r = c.client(0).get(k, Some("quorum")).await;
        assert_eq!((r.status, r.body.as_slice()), (200, k.as_bytes()), "{k}");
    }
    c.shutdown().await;
}
