//! Hinted handoff: writes missed by a down replica are delivered when it comes back.

mod common;

use std::time::Duration;

use common::cluster::TestCluster;
use common::eventually;

const DEADLINE: Duration = Duration::from_secs(30);

#[tokio::test]
async fn missed_write_is_delivered_after_recovery() {
    let mut c = TestCluster::start(3).await;
    c.crash(2).await;
    let r = c
        .client(0)
        .put("k", "written-while-down", Some("quorum"))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(
        r.json()["acks"],
        2,
        "the hint does not count as an acknowledgement"
    );
    assert!(
        c.node(0).hints.pending(c.id(2)) > 0,
        "the coordinator keeps a hint for the down replica"
    );
    c.restart(2).await;
    assert!(
        eventually(DEADLINE, || async {
            c.local_value(2, "k").as_deref() == Some(b"written-while-down")
        })
        .await,
        "the hint should be delivered once node 2 is up"
    );
    assert!(eventually(DEADLINE, || async { c.node(0).hints.pending(c.id(2)) == 0 }).await);
    c.shutdown().await;
}

#[tokio::test]
async fn hints_survive_a_coordinator_restart() {
    let mut c = TestCluster::start(3).await;
    c.crash(2).await;
    assert_eq!(c.client(1).put("k", "v", Some("quorum")).await.status, 200);
    let target = c.id(2);
    assert!(c.node(1).hints.pending(target) > 0);
    c.crash(1).await;
    c.restart(1).await;
    assert!(c.node(1).hints.pending(target) > 0, "hints are on disk");
    c.restart(2).await;
    assert!(
        eventually(DEADLINE, || async {
            c.local_value(2, "k").as_deref() == Some(b"v")
        })
        .await,
        "the restarted coordinator should still deliver its hint"
    );
    c.shutdown().await;
}

#[tokio::test]
async fn delete_while_a_replica_is_down_stays_deleted() {
    let mut c = TestCluster::start(3).await;
    assert_eq!(c.client(0).put("k", "old", Some("all")).await.status, 200);
    c.crash(2).await;
    assert_eq!(c.client(0).delete("k", Some("quorum")).await.status, 200);
    assert_eq!(c.client(1).get("k", Some("quorum")).await.status, 404);
    c.restart(2).await;
    // Node 2 comes back holding the old value; the delete reaches it as a tombstone.
    assert!(
        eventually(DEADLINE, || async {
            c.local_record(2, "k").is_some_and(|r| r.is_tombstone())
        })
        .await,
        "the returning replica should receive the tombstone"
    );
    for i in 0..3 {
        assert_eq!(
            c.client(i).get("k", Some("quorum")).await.status,
            404,
            "through node {i}"
        );
        assert_eq!(
            c.client(i).get("k", Some("all")).await.status,
            404,
            "through node {i}"
        );
    }
    c.shutdown().await;
}
