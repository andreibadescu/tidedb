//! Replication: coordinators, consistency levels, last-write-wins and read repair.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::cluster::TestCluster;
use common::eventually;
use tidekv_types::{Clock, ManualClock, SystemClock, Timestamp};

const DEADLINE: Duration = Duration::from_secs(10);

/// No hint delivery during the test, so only the mechanism under test can fix replicas.
fn no_hints(_: usize, c: &mut tidekv_node::Config) {
    c.hint_interval_ms = 3_600_000;
}

#[tokio::test]
async fn any_node_coordinates_even_when_it_is_not_a_replica() {
    let c = TestCluster::start(4).await;
    let key = (0..)
        .map(|i| format!("key-{i}"))
        .find(|k| !c.replicas_of(k).contains(&0))
        .unwrap();
    let replicas = c.replicas_of(&key);
    assert_eq!(replicas.len(), 3);
    let r = c.client(0).put(&key, "v", None).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(r.json()["acks"].as_u64().unwrap() >= 2);
    assert!(
        eventually(DEADLINE, || async {
            replicas
                .iter()
                .all(|&i| c.local_value(i, &key).as_deref() == Some(b"v"))
        })
        .await,
        "every replica should store the write"
    );
    assert_eq!(
        c.local_value(0, &key),
        None,
        "the coordinator is not a replica and keeps no copy"
    );
    c.shutdown().await;
}

#[tokio::test]
async fn quorum_write_succeeds_with_one_replica_down() {
    let mut c = TestCluster::start(3).await;
    c.crash(2).await;
    let r = c.client(0).put("k", "v", Some("quorum")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["acks"], 2);
    assert_eq!(c.client(1).get("k", Some("quorum")).await.body, b"v");
    c.shutdown().await;
}

#[tokio::test]
async fn all_write_fails_with_one_replica_down_and_says_why() {
    let mut c = TestCluster::start(3).await;
    c.crash(2).await;
    for _ in 0..2 {
        // Once before and once after the failure detector notices.
        let r = c.client(0).put("k", "v", Some("all")).await;
        assert_eq!(r.status, 503, "{}", r.text());
        assert_eq!(r.error_code(), "insufficient_replicas");
        let msg = r.json()["error"]["message"].as_str().unwrap().to_string();
        assert!(msg.contains("3 replicas required, 2 answered"), "{msg}");
        assert!(
            eventually(DEADLINE, || async {
                c.status_seen_by(0, 2).as_deref() == Some("down")
            })
            .await
        );
    }
    c.shutdown().await;
}

#[tokio::test]
async fn read_at_one_succeeds_with_two_replicas_down() {
    let mut c = TestCluster::start(3).await;
    assert_eq!(c.client(0).put("k", "v", Some("all")).await.status, 200);
    c.crash(1).await;
    c.crash(2).await;
    let r = c.client(0).get("k", Some("one")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.body, b"v");
    let r = c.client(0).get("k", Some("quorum")).await;
    assert_eq!(r.status, 503);
    assert_eq!(r.error_code(), "insufficient_replicas");
    c.shutdown().await;
}

#[tokio::test]
async fn quorum_read_after_quorum_write_sees_it_through_every_node() {
    let c = TestCluster::start_with(3, no_hints).await;
    assert_eq!(c.client(0).put("k", "v1", Some("all")).await.status, 200);
    c.partition(2);
    let r = c.client(0).put("k", "v2", Some("quorum")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    c.heal();
    assert_eq!(
        c.local_value(2, "k").as_deref(),
        Some(&b"v1"[..]),
        "node 2 missed the write"
    );
    for i in 0..3 {
        let r = c.client(i).get("k", Some("quorum")).await;
        assert_eq!(r.status, 200, "{}", r.text());
        assert_eq!(r.body, b"v2", "quorum read through node {i}");
    }
    c.shutdown().await;
}

#[tokio::test]
async fn concurrent_writes_converge_on_the_newest() {
    let c = TestCluster::start(3).await;
    let (a, b) = (c.client(0), c.client(1));
    let (ra, rb) = tokio::join!(a.put("k", "from-a", None), b.put("k", "from-b", None));
    assert_eq!((ra.status, rb.status), (200, 200));
    let ts = |r: &common::Resp| {
        r.json()["timestamp"]
            .as_str()
            .unwrap()
            .parse::<Timestamp>()
            .unwrap()
    };
    let winner: &[u8] = if ts(&ra) > ts(&rb) {
        b"from-a"
    } else {
        b"from-b"
    };
    assert!(
        eventually(DEADLINE, || async {
            (0..3).all(|i| c.local_value(i, "k").as_deref() == Some(winner))
        })
        .await,
        "every replica should hold the write with the higher timestamp"
    );
    for i in 0..3 {
        assert_eq!(c.client(i).get("k", None).await.body, winner);
    }
    c.shutdown().await;
}

#[tokio::test]
async fn read_repair_fixes_a_stale_replica() {
    let c = TestCluster::start_with(3, no_hints).await;
    assert_eq!(c.client(0).put("k", "old", Some("all")).await.status, 200);
    c.partition(2);
    assert_eq!(
        c.client(0).put("k", "new", Some("quorum")).await.status,
        200
    );
    c.heal();
    assert!(c.wait_converged(DEADLINE).await);
    assert_eq!(c.local_value(2, "k").as_deref(), Some(&b"old"[..]));
    let r = c.client(0).get("k", Some("all")).await;
    assert_eq!(r.body, b"new", "the client gets the newest value");
    assert!(
        eventually(DEADLINE, || async {
            c.local_value(2, "k").as_deref() == Some(b"new")
        })
        .await,
        "read repair should update the stale replica"
    );
    c.shutdown().await;
}

#[tokio::test]
async fn a_replica_with_a_slow_clock_still_orders_causal_writes() {
    let now = SystemClock.now_ms();
    let ahead: Arc<dyn Clock> = ManualClock::new(now + 60_000);
    let behind: Arc<dyn Clock> = ManualClock::new(now);
    let c = TestCluster::start_with_clocks(
        3,
        |_, _| {},
        |i| match i {
            0 => Some(ahead.clone()),
            1 => Some(behind.clone()),
            _ => None,
        },
    )
    .await;
    // Node 0's clock is a minute ahead. Node 1 (behind) stores that write as a replica...
    let first = c.client(0).put("k", "first", Some("all")).await;
    assert_eq!(first.status, 200);
    // ...so its clock has moved past it, and its own later write wins.
    let second = c.client(1).put("k", "second", Some("quorum")).await;
    assert_eq!(second.status, 200);
    let ts = |r: &common::Resp| {
        r.json()["timestamp"]
            .as_str()
            .unwrap()
            .parse::<Timestamp>()
            .unwrap()
    };
    assert!(
        ts(&second) > ts(&first),
        "{} should be after {}",
        ts(&second),
        ts(&first)
    );
    assert!(
        ts(&first).wall_ms >= now + 60_000,
        "node 0 really runs a minute ahead"
    );
    assert_eq!(c.client(2).get("k", Some("quorum")).await.body, b"second");
    c.shutdown().await;
}

#[tokio::test]
async fn writes_reach_a_replica_at_its_new_address() {
    let mut c = TestCluster::start(3).await;
    c.stop(2).await;
    c.restart_with(2, |cfg| {
        cfg.listen = "127.0.0.1:0".into();
        cfg.peer_listen = "127.0.0.1:0".into();
    })
    .await;
    let new_addr = c.configs[2].peer_listen.clone();
    let id = c.id(2);
    assert!(
        eventually(DEADLINE, || async {
            c.node(0).membership.peer_addr(id).as_deref() == Some(new_addr.as_str())
        })
        .await
    );
    assert!(c.wait_converged(DEADLINE).await);
    let r = c.client(0).put("k", "v", Some("all")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(c.local_value(2, "k").as_deref(), Some(&b"v"[..]));
    c.shutdown().await;
}

#[tokio::test]
async fn public_api_behaves_the_same_on_a_three_node_cluster() {
    let c = TestCluster::start(3).await;
    let api = c.client(1);
    let put = api.put("user:1", "alice", None).await;
    assert_eq!(put.status, 200);
    assert!(put.json()["acks"].as_u64().unwrap() >= 2);
    let got = c.client(2).get("user:1", None).await;
    assert_eq!(got.body, b"alice");
    assert!(got.timestamp.is_some());
    assert_eq!(api.get("missing", None).await.status, 404);
    assert_eq!(
        api.put("k", "v", Some("two")).await.error_code(),
        "invalid_request"
    );
    assert_eq!(
        api.put("big", vec![0u8; tidekv_types::MAX_VALUE_LEN + 1], None)
            .await
            .status,
        413
    );
    assert_eq!(api.delete("user:1", Some("all")).await.status, 200);
    assert_eq!(c.client(0).get("user:1", Some("all")).await.status, 404);
    c.shutdown().await;
}
