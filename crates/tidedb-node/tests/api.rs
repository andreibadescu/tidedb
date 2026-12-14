//! Client API against a single in-process node.

mod common;

use std::time::Duration;

use common::{Client, eventually, test_config};
use tidedb_node::{RunningNode, StartOptions};
use tidedb_types::MAX_VALUE_LEN;

async fn start() -> (tempfile::TempDir, RunningNode, Client) {
    let dir = tempfile::tempdir().unwrap();
    let mut node = RunningNode::start(test_config(dir.path()), StartOptions::default())
        .await
        .unwrap();
    node.wait_started().await.unwrap();
    let client = Client::new(node.client_addr);
    (dir, node, client)
}

#[tokio::test]
async fn put_get_delete_round_trip() {
    let (_dir, node, c) = start().await;
    let put = c.put("user:1", "alice", None).await;
    assert_eq!(put.status, 200, "{}", put.text());
    let body = put.json();
    assert_eq!(body["key"], "user:1");
    assert_eq!(body["acks"], 1);
    let ts = body["timestamp"].as_str().unwrap().to_string();
    assert!(ts.parse::<tidedb_types::Timestamp>().is_ok(), "{ts}");

    let got = c.get("user:1", None).await;
    assert_eq!(got.status, 200);
    assert_eq!(got.body, b"alice");
    assert_eq!(got.timestamp.as_deref(), Some(ts.as_str()));

    let del = c.delete("user:1", Some("quorum")).await;
    assert_eq!(del.status, 200, "{}", del.text());
    let gone = c.get("user:1", None).await;
    assert_eq!(gone.status, 404);
    assert_eq!(gone.error_code(), "not_found");
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn missing_key_is_404_and_delete_of_missing_key_succeeds() {
    let (_dir, node, c) = start().await;
    let r = c.get("never-written", None).await;
    assert_eq!(r.status, 404);
    assert_eq!(r.error_code(), "not_found");
    assert_eq!(c.delete("never-written", None).await.status, 200);
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn keys_with_slashes_and_unicode_round_trip() {
    let (_dir, node, c) = start().await;
    for key in ["a/b/c", "émoji 🚀", "with?query&chars"] {
        assert_eq!(c.put(key, key, None).await.status, 200, "{key}");
        let got = c.get(key, None).await;
        assert_eq!(got.body, key.as_bytes(), "{key}");
    }
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_consistency_lists_allowed_values() {
    let (_dir, node, c) = start().await;
    let r = c.put("k", "v", Some("two")).await;
    assert_eq!(r.status, 400);
    assert_eq!(r.error_code(), "invalid_request");
    let msg = r.json()["error"]["message"].as_str().unwrap().to_string();
    assert!(msg.contains("one, quorum, all"), "{msg}");
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn oversized_values_and_keys_are_413() {
    let (_dir, node, c) = start().await;
    assert_eq!(
        c.put("max", vec![b'x'; MAX_VALUE_LEN], None).await.status,
        200
    );
    let r = c.put("big", vec![b'x'; MAX_VALUE_LEN + 1], None).await;
    assert_eq!(r.status, 413);
    assert_eq!(r.error_code(), "too_large");
    // A much larger body is rejected before it is fully read. The server answers 413 and
    // closes the connection, so a client that is still uploading may see a reset instead.
    if let Some(r) = c.try_put("big", vec![b'x'; MAX_VALUE_LEN * 3], None).await {
        assert_eq!(r.status, 413);
        assert_eq!(r.error_code(), "too_large");
    }
    let r = c.put(&"k".repeat(1025), "v", None).await;
    assert_eq!(r.status, 413);
    assert_eq!(c.get("big", None).await.status, 404);
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn unknown_paths_return_json_404() {
    let (_dir, node, c) = start().await;
    let r = c.get_path("/v2/nothing").await;
    assert_eq!(r.status, 404);
    assert_eq!(r.error_code(), "not_found");
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn readiness_during_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let (release, wait) = tokio::sync::oneshot::channel();
    let opts = StartOptions {
        before_recovery: Some(wait),
        ..Default::default()
    };
    let mut node = RunningNode::start(test_config(dir.path()), opts)
        .await
        .unwrap();
    let c = Client::new(node.client_addr);
    assert_eq!(c.get_path("/health/live").await.status, 200);
    assert_eq!(c.get_path("/health/ready").await.status, 503);
    let r = c.get("k", None).await;
    assert_eq!(r.status, 503);
    assert_eq!(r.error_code(), "unavailable");
    release.send(()).unwrap();
    node.wait_started().await.unwrap();
    assert!(
        eventually(Duration::from_secs(5), || async {
            c.get_path("/health/ready").await.status == 200
        })
        .await
    );
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn data_survives_crash_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config(dir.path());
    let mut node = RunningNode::start(config.clone(), StartOptions::default())
        .await
        .unwrap();
    node.wait_started().await.unwrap();
    let c = Client::new(node.client_addr);
    for i in 0..200 {
        assert_eq!(
            c.put(&format!("k{i}"), format!("v{i}"), None).await.status,
            200
        );
    }
    let id = node.node_id;
    node.crash().await;
    let mut node = RunningNode::start(config, StartOptions::default())
        .await
        .unwrap();
    node.wait_started().await.unwrap();
    assert_eq!(node.node_id, id, "restart keeps the node identity");
    let c = Client::new(node.client_addr);
    for i in 0..200 {
        assert_eq!(
            c.get(&format!("k{i}"), None).await.body,
            format!("v{i}").as_bytes()
        );
    }
    node.shutdown().await.unwrap();
}
