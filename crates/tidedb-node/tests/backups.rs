//! The node's part of backups: snapshots over the admin API, and loading records with their
//! timestamps.

mod common;

use std::time::Duration;

use common::cluster::TestCluster;
use common::eventually;
use tidedb_types::api::SnapshotInfo;
use tidedb_types::{Clock, Record, SystemClock, Timestamp};

const DEADLINE: Duration = Duration::from_secs(10);

fn snapshot_body(name: &str) -> String {
    serde_json::json!({ "name": name }).to_string()
}

#[tokio::test]
async fn node_snapshot_over_the_api() {
    let c = TestCluster::start(1).await;
    let client = c.client(0);
    for i in 0..200 {
        assert_eq!(
            client
                .put(&format!("k{i}"), format!("v{i}"), None)
                .await
                .status,
            200
        );
    }
    c.node(0).storage.flush().unwrap();
    for i in 0..50 {
        assert_eq!(client.delete(&format!("k{i}"), None).await.status, 200);
    }

    let created = client
        .post_body("/v1/admin/snapshots", snapshot_body("nightly"))
        .await;
    assert_eq!(created.status, 201, "{}", created.text());
    let info: SnapshotInfo = serde_json::from_slice(&created.body).unwrap();
    assert_eq!(info.name, "nightly");
    assert_eq!(info.node_id, c.id(0).to_string());
    assert_eq!(info.files[0].path, "MANIFEST");
    assert_eq!(
        info.files.len(),
        3,
        "MANIFEST and two SSTables: {:?}",
        info.files
    );

    let listed = client.get_path("/v1/admin/snapshots").await;
    assert_eq!(listed.status, 200);
    let list: Vec<SnapshotInfo> = serde_json::from_slice(&listed.body).unwrap();
    assert_eq!(list, vec![info.clone()]);

    let dir = c.configs[0].data_dir.join("snapshots/nightly");
    for f in &info.files {
        let got = client
            .get_path(&format!("/v1/admin/snapshots/nightly/{}", f.path))
            .await;
        assert_eq!(got.status, 200, "{}", f.path);
        assert_eq!(got.body.len() as u64, f.bytes, "{}", f.path);
        assert_eq!(
            got.body,
            std::fs::read(dir.join(&f.path)).unwrap(),
            "{}",
            f.path
        );
    }
    // Only listed files can be downloaded. (`..` is percent-encoded: the HTTP client would
    // resolve a plain one before sending.)
    for path in [
        "snapshot.json",
        "sst%2F..%2FMANIFEST",
        "..%2F..%2Fnode.json",
        "%2E%2E/%2E%2E/node.json",
        "sst/999999.sst",
    ] {
        let r = client
            .get_path(&format!("/v1/admin/snapshots/nightly/{path}"))
            .await;
        assert_eq!(r.status, 404, "{path}: {}", r.text());
    }
    assert_eq!(
        client
            .get_path("/v1/admin/snapshots/other/MANIFEST")
            .await
            .status,
        404
    );

    let deleted = client.delete_path("/v1/admin/snapshots/nightly").await;
    assert_eq!(deleted.status, 200, "{}", deleted.text());
    assert!(!dir.exists());
    let list: Vec<SnapshotInfo> =
        serde_json::from_slice(&client.get_path("/v1/admin/snapshots").await.body).unwrap();
    assert!(list.is_empty());
    assert_eq!(
        client
            .delete_path("/v1/admin/snapshots/nightly")
            .await
            .error_code(),
        "not_found"
    );
    c.shutdown().await;
}

#[tokio::test]
async fn snapshot_names_are_checked() {
    let c = TestCluster::start(1).await;
    let client = c.client(0);
    client.put("k", "v", None).await;
    let long = "a".repeat(65);
    for name in ["../x", ".hidden", long.as_str(), "", "a/b", "x y"] {
        let r = client
            .post_body("/v1/admin/snapshots", snapshot_body(name))
            .await;
        assert_eq!(r.status, 400, "{name:?}: {}", r.text());
        assert_eq!(r.error_code(), "invalid_request");
    }
    let r = client.post_body("/v1/admin/snapshots", "not json").await;
    assert_eq!(r.error_code(), "invalid_request");
    let ok = "a".repeat(64);
    assert_eq!(
        client
            .post_body("/v1/admin/snapshots", snapshot_body(&ok))
            .await
            .status,
        201
    );
    assert_eq!(
        client
            .post_body("/v1/admin/snapshots", snapshot_body("nightly"))
            .await
            .status,
        201
    );
    let again = client
        .post_body("/v1/admin/snapshots", snapshot_body("nightly"))
        .await;
    assert_eq!(again.status, 409, "{}", again.text());
    assert_eq!(again.error_code(), "conflict");
    // Nothing was created outside the snapshots directory, and only the two valid names inside.
    let data = &c.configs[0].data_dir;
    let mut names: Vec<String> = std::fs::read_dir(data.join("snapshots"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, vec![ok, "nightly".to_string()]);
    assert!(!data.join("x").exists() && !data.parent().unwrap().join("x").exists());
    c.shutdown().await;
}

fn load_body(records: &[Record]) -> Vec<u8> {
    postcard::to_allocvec(records).unwrap()
}

#[tokio::test]
async fn loaded_records_keep_their_timestamps() {
    let c = TestCluster::start(3).await;
    let client = c.client(0);
    let ahead = Timestamp::new(SystemClock.now_ms() + 3_600_000, 7, 42);
    let records = vec![
        Record::put("restored", "from the backup", ahead),
        Record::tombstone("gone", ahead),
    ];
    let r = client
        .post_body("/v1/admin/load?consistency=all", load_body(&records))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["records"], 2);
    for i in 0..3 {
        assert_eq!(
            c.local_record(i, "restored"),
            Some(records[0].clone()),
            "node {i}"
        );
        assert_eq!(
            c.local_record(i, "gone"),
            Some(records[1].clone()),
            "node {i}"
        );
    }
    let got = client.get("restored", Some("all")).await;
    assert_eq!(got.body, b"from the backup");
    assert_eq!(got.timestamp.as_deref(), Some(ahead.to_string().as_str()));

    // A write made after the load wins, although the node's wall clock is an hour behind.
    let w = client
        .put("restored", "after the restore", Some("all"))
        .await;
    assert_eq!(w.status, 200);
    let ts: Timestamp = w.json()["timestamp"].as_str().unwrap().parse().unwrap();
    assert!(ts > ahead, "{ts} must be newer than the loaded {ahead}");
    assert_eq!(
        client.get("restored", Some("all")).await.body,
        b"after the restore"
    );

    // Invalid input.
    let bad = client
        .post_body("/v1/admin/load", b"\xff\xff\xff".to_vec())
        .await;
    assert_eq!(bad.error_code(), "invalid_request", "{}", bad.text());
    let big = Record::put("big", vec![0u8; 17 * 1024 * 1024], ahead);
    let too_large = client.post_body("/v1/admin/load", load_body(&[big])).await;
    assert_eq!(too_large.status, 413, "{}", too_large.text());
    c.shutdown().await;
}

#[tokio::test]
async fn load_needs_the_replicas() {
    let mut c = TestCluster::start(3).await;
    c.crash(2).await;
    assert!(
        eventually(DEADLINE, || async {
            c.status_seen_by(0, 2).as_deref() == Some("down")
        })
        .await
    );
    let records: Vec<Record> = (0..20)
        .map(|i| Record::put(format!("k{i}"), "v", Timestamp::new(1, i, 1)))
        .collect();
    let r = c
        .client(0)
        .post_body("/v1/admin/load?consistency=all", load_body(&records))
        .await;
    assert_eq!(r.status, 503, "{}", r.text());
    assert_eq!(r.error_code(), "insufficient_replicas");
    // At quorum the same batch succeeds; the down node gets hints.
    let r = c
        .client(0)
        .post_body("/v1/admin/load?consistency=quorum", load_body(&records))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    c.shutdown().await;
}
