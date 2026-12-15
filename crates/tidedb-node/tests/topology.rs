//! Topology changes: joining with streaming, decommissioning and removing dead nodes.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use common::cluster::TestCluster;
use common::eventually;

const DEADLINE: Duration = Duration::from_secs(60);

async fn write_keys(c: &TestCluster, keys: &[String], cl: &str) {
    for chunk in keys.chunks(50) {
        let writes = chunk.iter().enumerate().map(|(i, k)| {
            let client = c.client(i % 3);
            async move { client.put(k, k.clone(), Some(cl)).await.status }
        });
        assert!(
            futures::future::join_all(writes)
                .await
                .iter()
                .all(|s| *s == 200)
        );
    }
}

#[tokio::test]
async fn a_new_node_streams_its_data_and_reads_stay_correct_during_the_join() {
    // No hint delivery: node 2 stays behind on the writes it missed, so a quorum read that
    // combined an empty new node with node 2 would miss acknowledged writes.
    let mut c = TestCluster::start_with(3, |_, cfg| cfg.hint_interval_ms = 3_600_000).await;
    let keys: Vec<String> = (0..1_000).map(|i| format!("key-{i}")).collect();
    c.partition(2);
    for chunk in keys.chunks(50) {
        let writes = chunk.iter().enumerate().map(|(i, k)| {
            let client = c.client(i % 2);
            async move { client.put(k, k.clone(), Some("quorum")).await.status }
        });
        assert!(
            futures::future::join_all(writes)
                .await
                .iter()
                .all(|s| *s == 200)
        );
    }
    c.heal();
    assert!(c.wait_converged(DEADLINE).await);

    let stop = Arc::new(AtomicBool::new(false));
    let reads = Arc::new(AtomicUsize::new(0));
    let reader = {
        let (stop, reads, keys) = (stop.clone(), reads.clone(), keys.clone());
        let clients: Vec<_> = (0..3).map(|i| c.client(i)).collect();
        tokio::spawn(async move {
            let mut bad = Vec::new();
            let mut n = 0usize;
            while !stop.load(Ordering::SeqCst) {
                let k = &keys[(n * 7919) % keys.len()];
                let r = clients[n % 3].get(k, Some("quorum")).await;
                if r.status != 200 || r.body != k.as_bytes() {
                    bad.push(format!("{k}: {} {}", r.status, r.text()));
                }
                n += 1;
                reads.fetch_add(1, Ordering::SeqCst);
            }
            bad
        })
    };
    let writer = {
        let (stop, client) = (stop.clone(), c.client(1));
        tokio::spawn(async move {
            let mut acked = Vec::new();
            let mut n = 0;
            while !stop.load(Ordering::SeqCst) {
                let k = format!("live-{n}");
                if client.put(&k, k.clone(), Some("quorum")).await.status == 200 {
                    acked.push(k);
                }
                n += 1;
            }
            acked
        })
    };

    let new = c.add_node().await;
    let new_node = c.node(new);
    let owned_by_new = |k: &String| {
        new_node
            .placement(k.as_bytes())
            .replicas
            .contains(&new_node.id)
    };
    // The node only reports ready after streaming, so it already holds its share.
    let owned: Vec<&String> = keys.iter().filter(|k| owned_by_new(k)).collect();
    assert!(
        owned.len() > 300,
        "the new node replicates {} of 1,000 keys",
        owned.len()
    );
    let missing: Vec<&&String> = owned
        .iter()
        .filter(|k| c.local_value(new, k).is_none())
        .collect();
    assert!(
        missing.is_empty(),
        "{} keys missing on the new node, e.g. {:?}",
        missing.len(),
        missing.first()
    );

    tokio::time::sleep(Duration::from_millis(300)).await;
    stop.store(true, Ordering::SeqCst);
    let bad = reader.await.unwrap();
    let acked = writer.await.unwrap();
    assert!(reads.load(Ordering::SeqCst) > 50);
    assert!(
        bad.is_empty(),
        "quorum reads failed during the join: {bad:?}"
    );
    let through_new = c.client(new);
    for k in keys.iter().chain(acked.iter()) {
        let r = through_new.get(k, Some("quorum")).await;
        assert_eq!(
            r.body,
            k.as_bytes(),
            "{k} through the new node: {} {}",
            r.status,
            r.text()
        );
    }
    assert!(
        eventually(DEADLINE, || async {
            acked
                .iter()
                .filter(|k| owned_by_new(k))
                .all(|k| c.local_value(new, k).is_some())
        })
        .await,
        "writes made during the join also reach the new node"
    );
    c.shutdown().await;
}

#[tokio::test]
async fn decommission_hands_data_over_and_leaves() {
    let mut c = TestCluster::start(4).await;
    let keys: Vec<String> = (0..400).map(|i| format!("key-{i}")).collect();
    write_keys(&c, &keys, "all").await;
    let leaving = 3;
    let r = c.client(leaving).post("/v1/admin/decommission").await;
    assert_eq!(r.status, 202, "{}", r.text());
    assert_eq!(r.json()["status"], "completed");
    let shared = c.nodes[leaving].as_ref().unwrap().shared().clone();
    assert!(
        eventually(DEADLINE, || async { shared.exit.is_cancelled() }).await,
        "the node asks its process to exit"
    );
    assert!(
        eventually(DEADLINE, || async {
            (0..3).all(|o| c.status_seen_by(o, leaving).as_deref() == Some("left"))
        })
        .await,
        "every node sees the node as left"
    );
    c.stop(leaving).await;
    for k in &keys {
        let replicas = c.replicas_of(k);
        assert_eq!(replicas.len(), 3);
        for i in replicas {
            assert_eq!(
                c.local_value(i, k).as_deref(),
                Some(k.as_bytes()),
                "{k} missing on new replica {i}"
            );
        }
        assert_eq!(c.client(0).get(k, Some("quorum")).await.body, k.as_bytes());
    }
    c.shutdown().await;
}

/// Starts a decommission of node `i` with a request that runs in its own task, and waits until
/// the node is `leaving`. Its calls to peers are slowed down so the hand-over takes a while.
async fn start_slow_decommission(
    c: &TestCluster,
    i: usize,
) -> tokio::task::JoinHandle<common::Resp> {
    c.node(i).transport.set_delay(Duration::from_millis(15));
    let client = c.client(i);
    let request = tokio::spawn(async move { client.post("/v1/admin/decommission").await });
    let node = c.node(i);
    assert!(
        eventually(DEADLINE, || async {
            node.membership.me().status.as_str() == "leaving"
        })
        .await,
        "node {i} starts leaving"
    );
    request
}

async fn assert_left_and_keys_readable(c: &mut TestCluster, leaving: usize, keys: &[String]) {
    let shared = c.nodes[leaving].as_ref().unwrap().shared().clone();
    assert!(
        eventually(DEADLINE, || async {
            (0..c.nodes.len())
                .filter(|&o| o != leaving)
                .all(|o| c.status_seen_by(o, leaving).as_deref() == Some("left"))
        })
        .await,
        "every node sees node {leaving} as left"
    );
    assert!(
        eventually(DEADLINE, || async { shared.exit.is_cancelled() }).await,
        "the node asks its process to exit"
    );
    c.stop(leaving).await;
    for k in keys {
        assert_eq!(
            c.client(0).get(k, Some("all")).await.body,
            k.as_bytes(),
            "{k}"
        );
    }
}

#[tokio::test]
async fn a_decommission_finishes_when_its_client_disconnects() {
    let mut c = TestCluster::start(4).await;
    let keys: Vec<String> = (0..400).map(|i| format!("key-{i}")).collect();
    write_keys(&c, &keys, "all").await;
    let leaving = 3;
    let request = start_slow_decommission(&c, leaving).await;
    // The client goes away mid-way: its task is dropped, which closes the connection.
    request.abort();
    assert!(matches!(request.await, Err(e) if e.is_cancelled()));
    assert_eq!(
        c.node(leaving).membership.me().status.as_str(),
        "leaving",
        "the client disconnected while the data was still being handed over"
    );
    assert_left_and_keys_readable(&mut c, leaving, &keys).await;
    c.shutdown().await;
}

#[tokio::test]
async fn a_repeated_decommission_request_waits_for_the_running_one() {
    let mut c = TestCluster::start(4).await;
    let keys: Vec<String> = (0..200).map(|i| format!("key-{i}")).collect();
    write_keys(&c, &keys, "all").await;
    let leaving = 3;
    let first = start_slow_decommission(&c, leaving).await;
    let second = c.client(leaving).post("/v1/admin/decommission").await;
    let first = first.await.unwrap();
    assert_eq!(
        (first.status, second.status),
        (202, 202),
        "{}",
        second.text()
    );
    assert_eq!(second.json()["status"], "completed", "{}", second.text());
    assert_eq!(
        first.json(),
        second.json(),
        "both requests report the same decommission"
    );
    assert_left_and_keys_readable(&mut c, leaving, &keys).await;
    c.shutdown().await;
}

#[tokio::test]
async fn the_last_node_cannot_be_decommissioned() {
    let c = TestCluster::start(1).await;
    let r = c.client(0).post("/v1/admin/decommission").await;
    assert_eq!(r.status, 400);
    assert_eq!(r.error_code(), "invalid_request");
    c.shutdown().await;
}

#[tokio::test]
async fn removing_a_live_node_is_refused() {
    let c = TestCluster::start(3).await;
    let r = c
        .client(0)
        .post(&format!("/v1/admin/remove/{}", c.id(2)))
        .await;
    assert_eq!(r.status, 400);
    assert_eq!(r.error_code(), "invalid_request");
    let msg = r.json()["error"]["message"].as_str().unwrap().to_string();
    assert!(msg.contains("Decommission"), "{msg}");
    assert_eq!(
        c.client(0).post("/v1/admin/remove/not-a-uuid").await.status,
        400
    );
    c.shutdown().await;
}

#[tokio::test]
async fn a_dead_node_is_replaced_and_replication_restored() {
    let mut c = TestCluster::start(4).await;
    let keys: Vec<String> = (0..400).map(|i| format!("key-{i}")).collect();
    write_keys(&c, &keys, "all").await;
    let dead = 3;
    let dead_id = c.id(dead);
    c.crash(dead).await;
    assert!(
        eventually(DEADLINE, || async {
            (0..3).all(|o| c.status_seen_by(o, dead).as_deref() == Some("down"))
        })
        .await
    );
    let r = c
        .client(0)
        .post(&format!("/v1/admin/remove/{dead_id}"))
        .await;
    assert_eq!(r.status, 202, "{}", r.text());
    assert!(
        eventually(DEADLINE, || async {
            (0..3).all(|o| c.status_seen_by(o, dead).as_deref() == Some("left"))
        })
        .await,
        "every live node sees the dead node as left"
    );
    assert!(
        eventually(DEADLINE, || async {
            keys.iter().all(|k| {
                let replicas = c.replicas_of(k);
                replicas.len() == 3 && replicas.iter().all(|&i| c.local_value(i, k).is_some())
            })
        })
        .await,
        "after repair every key has 3 replicas again"
    );
    c.shutdown().await;
}

#[tokio::test]
async fn a_decommissioned_node_that_restarts_stays_idle() {
    let mut c = TestCluster::start(4).await;
    let leaving = 3;
    assert_eq!(
        c.client(leaving)
            .post("/v1/admin/decommission")
            .await
            .status,
        202
    );
    assert!(
        eventually(DEADLINE, || async {
            (0..3).all(|o| c.status_seen_by(o, leaving).as_deref() == Some("left"))
        })
        .await
    );
    c.stop(leaving).await;
    // What Kubernetes does until the pod is removed: start the container again.
    c.restart(leaving).await;
    let idle = c.client(leaving);
    assert_eq!(idle.get_path("/health/live").await.status, 200);
    assert_eq!(idle.get_path("/health/ready").await.status, 503);
    let r = idle.put("k", "v", None).await;
    assert_eq!(r.status, 503);
    assert!(r.text().contains("decommissioned"), "{}", r.text());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        (0..3).all(|o| c.status_seen_by(o, leaving).as_deref() == Some("left")),
        "it did not rejoin"
    );
    c.shutdown().await;
}
