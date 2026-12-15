//! Several regions: copies per region, `local_quorum`, and writes that reach every region.

mod common;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use common::cluster::TestCluster;
use common::eventually;
use tidedb_node::{RunningNode, StartOptions};
use tidedb_types::{Record, Timestamp};

const DEADLINE: Duration = Duration::from_secs(60);

/// Nodes 0 to 2 in `eu`, 3 to 5 in `us`, each region in zones a, b, c.
const SIX: [(&str, &str); 6] = [
    ("eu", "a"),
    ("eu", "b"),
    ("eu", "c"),
    ("us", "a"),
    ("us", "b"),
    ("us", "c"),
];

async fn six_nodes(replication: &str, tweak: impl Fn(&mut tidedb_node::Config)) -> TestCluster {
    TestCluster::start_with(6, |i, cfg| {
        cfg.region = SIX[i].0.into();
        cfg.zone = SIX[i].1.into();
        cfg.replication_factor = replication.parse().unwrap();
        tweak(cfg);
    })
    .await
}

async fn write_keys(c: &TestCluster, keys: &[String], cl: &str, nodes: &[usize]) {
    for chunk in keys.chunks(50) {
        let writes = chunk.iter().enumerate().map(|(i, k)| {
            let client = c.client(nodes[i % nodes.len()]);
            async move { client.put(k, k.clone(), Some(cl)).await }
        });
        for r in futures::future::join_all(writes).await {
            assert_eq!(r.status, 200, "{}", r.text());
        }
    }
}

async fn wait_down(c: &TestCluster, observers: &[usize], subjects: &[usize]) {
    for &o in observers {
        assert!(
            eventually(DEADLINE, || async {
                subjects
                    .iter()
                    .all(|s| c.status_seen_by(o, *s).as_deref() == Some("down"))
            })
            .await,
            "node {o} does not see {subjects:?} as down"
        );
    }
}

/// Every key of a scan through node `i` at `cl`, or the error status and code of the page that failed.
async fn scan_keys(c: &TestCluster, i: usize, cl: &str) -> Result<BTreeSet<String>, (u16, String)> {
    let mut keys = BTreeSet::new();
    let mut cursor: Option<String> = None;
    loop {
        let path = match &cursor {
            Some(next) => format!("/v1/scan?cursor={next}&consistency={cl}&values=false"),
            None => format!("/v1/scan?consistency={cl}&values=false"),
        };
        let r = c.client(i).get_path(&path).await;
        if r.status != 200 {
            return Err((r.status, r.error_code()));
        }
        let page = r.json();
        for rec in page["records"].as_array().unwrap() {
            keys.insert(rec["key"].as_str().unwrap().to_string());
        }
        match page["next"].as_str() {
            Some(next) => cursor = Some(next.to_string()),
            None => return Ok(keys),
        }
    }
}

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
async fn local_quorum_keeps_working_without_the_other_region() {
    let mut c = six_nodes("3", |_| {}).await;
    let keys: Vec<String> = (0..200).map(|i| format!("key-{i}")).collect();
    write_keys(&c, &keys, "all", &[0, 1, 2, 3, 4, 5]).await;
    for k in &keys {
        assert_eq!(
            c.replicas_of(k).len(),
            6,
            "{k}: three copies in each region"
        );
    }

    // Region us is lost.
    for i in [3, 4, 5] {
        c.crash(i).await;
    }
    wait_down(&c, &[0, 1, 2], &[3, 4, 5]).await;
    for (n, k) in keys.iter().enumerate() {
        for cl in ["local_quorum", "one"] {
            let r = c.client(n % 3).get(k, Some(cl)).await;
            assert_eq!(
                (r.status, r.body.as_slice()),
                (200, k.as_bytes()),
                "{k} at {cl}"
            );
        }
    }
    let during: Vec<String> = (0..100).map(|i| format!("during-{i}")).collect();
    write_keys(&c, &during, "local_quorum", &[0]).await;
    let r = c.client(0).put("needs-us", "x", Some("local_quorum")).await;
    assert_eq!(
        r.json()["acks"],
        2,
        "answers once 2 of the 3 eu replicas acknowledge"
    );
    let r = c.client(0).put("needs-us", "x", Some("quorum")).await;
    assert_eq!(
        (r.status, r.error_code().as_str()),
        (503, "insufficient_replicas"),
        "{}",
        r.text()
    );
    assert!(
        r.text().contains('4'),
        "states the 4 required: {}",
        r.text()
    );

    // Scans at local_quorum need only this region.
    let mut expected: BTreeSet<String> = keys.iter().chain(&during).cloned().collect();
    expected.insert("needs-us".into());
    assert_eq!(scan_keys(&c, 1, "local_quorum").await.unwrap(), expected);
    assert_eq!(
        scan_keys(&c, 1, "quorum").await.unwrap_err(),
        (503, "insufficient_replicas".into())
    );

    // With one eu replica down too, a local_quorum write is seen by a local_quorum read
    // through another eu node.
    c.crash(2).await;
    wait_down(&c, &[0, 1], &[2]).await;
    let late: Vec<String> = (0..50).map(|i| format!("late-{i}")).collect();
    for k in &late {
        let w = c
            .client(0)
            .put(k, format!("{k}-v2"), Some("local_quorum"))
            .await;
        assert_eq!(w.status, 200, "{}", w.text());
        let r = c.client(1).get(k, Some("local_quorum")).await;
        assert_eq!(
            (r.status, r.body),
            (200, format!("{k}-v2").into_bytes()),
            "{k}"
        );
    }

    // The us region comes back: hints bring it every write it missed.
    for i in [2, 3, 4, 5] {
        c.restart(i).await;
    }
    assert!(c.wait_converged(DEADLINE).await);
    let missed: Vec<String> = during.iter().chain(&late).cloned().collect();
    for k in &missed {
        assert!(
            eventually(DEADLINE, || async {
                [3, 4, 5].iter().all(|i| c.local_record(*i, k).is_some())
            })
            .await,
            "{k} did not reach every us replica"
        );
    }
    for (n, k) in during.iter().enumerate() {
        let r = c.client(3 + n % 3).get(k, Some("local_quorum")).await;
        assert_eq!(
            (r.status, r.body.as_slice()),
            (200, k.as_bytes()),
            "{k} through us"
        );
    }
    c.shutdown().await;
}

#[tokio::test]
async fn a_slow_region_does_not_delay_local_quorum() {
    // Nobody is marked down while calls to us are slow.
    let c = six_nodes("3", |cfg| {
        cfg.request_timeout_ms = 5_000;
        cfg.failure_timeout_ms = 60_000;
    })
    .await;
    for i in [3, 4, 5] {
        c.slow_link_to(i, Duration::from_secs(3));
    }
    for n in 0..20 {
        let started = Instant::now();
        let r = c
            .client(0)
            .put(&format!("fast-{n}"), "v", Some("local_quorum"))
            .await;
        let took = started.elapsed();
        assert_eq!(r.status, 200, "{}", r.text());
        assert!(
            took < Duration::from_millis(1_500),
            "local_quorum write {n} took {took:?}"
        );
    }
    let started = Instant::now();
    let r = c.client(0).put("slow", "v", Some("quorum")).await;
    let took = started.elapsed();
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(
        took >= Duration::from_secs(3),
        "quorum needs a us replica, took {took:?}"
    );
    println!("quorum write with a slow region: {took:?}");
    c.shutdown().await;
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
