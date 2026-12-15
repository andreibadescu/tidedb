//! Prometheus metrics served at `/metrics`.

mod common;

use std::collections::HashSet;
use std::time::Duration;

use common::cluster::TestCluster;
use common::{Client, eventually, test_config};
use tidedb_node::{RunningNode, StartOptions};

const DEADLINE: Duration = Duration::from_secs(20);

/// Value of the first sample whose name and labels start with `prefix`, e.g.
/// `tidedb_requests_total{op="put",status="ok"}`.
fn value(text: &str, prefix: &str) -> Option<f64> {
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .find(|l| {
            l.starts_with(prefix)
                && l[prefix.len()..]
                    .starts_with([' ', '{', ','])
                    .then_some(())
                    .is_some()
        })
        .and_then(|l| l.rsplit(' ').next())
        .and_then(|v| v.parse().ok())
}

async fn scrape(c: &Client) -> String {
    let r = c.get_path("/metrics").await;
    assert_eq!(r.status, 200);
    r.text()
}

/// Every sample belongs to a family declared with `# HELP` and `# TYPE`.
fn check_format(text: &str) {
    let mut declared = HashSet::new();
    let mut helped = HashSet::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("# TYPE ") {
            declared.insert(rest.split(' ').next().unwrap().to_string());
        } else if let Some(rest) = line.strip_prefix("# HELP ") {
            helped.insert(rest.split(' ').next().unwrap().to_string());
        } else if !line.is_empty() {
            let name = line.split(['{', ' ']).next().unwrap();
            assert!(name.starts_with("tidedb_"), "{line}");
            let family = ["_bucket", "_sum", "_count"]
                .iter()
                .find_map(|s| name.strip_suffix(s).filter(|f| declared.contains(*f)))
                .unwrap_or(name);
            assert!(
                declared.contains(family) && helped.contains(family),
                "undeclared family for {line}"
            );
            assert!(
                line.rsplit(' ').next().unwrap().parse::<f64>().is_ok(),
                "{line}"
            );
        }
    }
}

#[tokio::test]
async fn requests_are_counted_by_outcome_and_the_format_is_valid() {
    let c = TestCluster::start(1).await;
    let api = c.client(0);
    for i in 0..3 {
        assert_eq!(api.put(&format!("k{i}"), "v", None).await.status, 200);
    }
    assert_eq!(api.get("missing", None).await.status, 404);
    assert_eq!(api.put("k", "v", Some("two")).await.status, 400);
    let r = api
        .http
        .get(format!("{}/metrics", api.base))
        .send()
        .await
        .unwrap();
    assert_eq!(r.headers()["content-type"], "text/plain; version=0.0.4");
    let text = r.text().await.unwrap();
    check_format(&text);
    assert_eq!(
        value(&text, "tidedb_requests_total{op=\"put\",status=\"ok\"}"),
        Some(3.0)
    );
    assert_eq!(
        value(
            &text,
            "tidedb_requests_total{op=\"get\",status=\"not_found\"}"
        ),
        Some(1.0)
    );
    assert_eq!(
        value(
            &text,
            "tidedb_requests_total{op=\"put\",status=\"invalid_request\"}"
        ),
        Some(1.0)
    );
    assert_eq!(
        value(&text, "tidedb_request_duration_seconds_count{op=\"put\"}"),
        Some(4.0)
    );
    assert_eq!(value(&text, "tidedb_ready"), Some(1.0));
    assert_eq!(
        value(&text, "tidedb_cluster_members{status=\"up\"}"),
        Some(1.0)
    );
    assert_eq!(value(&text, "tidedb_ring_share_ratio"), Some(1.0));
    let replica_writes = value(
        &text,
        "tidedb_replica_requests_total{kind=\"write\",result=\"ok\"}",
    );
    assert!(
        replica_writes.unwrap_or(0.0) >= 3.0,
        "{}",
        text.lines()
            .filter(|l| l.contains("replica"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert!(text.contains(&format!(
        "tidedb_node_info{{node_id=\"{}\",cluster=\"tidedb\"",
        c.id(0)
    )));
    c.shutdown().await;
}

#[tokio::test]
async fn scan_pages_are_counted() {
    let c = TestCluster::start(3).await;
    let api = c.client(0);
    for i in 0..20 {
        assert_eq!(api.put(&format!("k{i}"), "v", None).await.status, 200);
    }
    let n = |text: &str, series: &str| value(text, series).unwrap_or(0.0);
    let ok = "tidedb_requests_total{op=\"scan\",status=\"ok\"}";
    let invalid = "tidedb_requests_total{op=\"scan\",status=\"invalid_request\"}";
    let count = "tidedb_request_duration_seconds_count{op=\"scan\"}";
    let replica = "tidedb_replica_requests_total{kind=\"scan\",result=\"ok\"}";
    let before = scrape(&api).await;
    assert_eq!(api.get_path("/v1/scan?limit=5").await.status, 200);
    assert_eq!(api.get_path("/v1/scan").await.status, 200);
    assert_eq!(api.get_path("/v1/scan?cursor=xyz").await.status, 400);
    let after = scrape(&api).await;
    check_format(&after);
    assert_eq!(n(&after, ok) - n(&before, ok), 2.0);
    assert_eq!(n(&after, invalid) - n(&before, invalid), 1.0);
    assert_eq!(n(&after, count) - n(&before, count), 3.0);
    assert!(n(&after, replica) > n(&before, replica), "{after}");
    c.shutdown().await;
}

#[tokio::test]
async fn metrics_are_served_during_startup() {
    let dir = tempfile::tempdir().unwrap();
    let (release, wait) = tokio::sync::oneshot::channel();
    let mut node = RunningNode::start(
        test_config(dir.path()),
        StartOptions {
            before_recovery: Some(wait),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let text = scrape(&Client::new(node.client_addr)).await;
    check_format(&text);
    assert_eq!(value(&text, "tidedb_ready"), Some(0.0));
    release.send(()).unwrap();
    node.wait_started().await.unwrap();
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn hints_and_down_peers_are_visible() {
    let mut c = TestCluster::start(3).await;
    let a = c.client(0);
    c.crash(2).await;
    assert!(
        eventually(DEADLINE, || async {
            let t = scrape(&a).await;
            value(&t, "tidedb_cluster_members{status=\"down\"}") == Some(1.0)
                && value(&t, "tidedb_cluster_members{status=\"up\"}") == Some(2.0)
        })
        .await,
        "the down peer should show in tidedb_cluster_members"
    );
    assert_eq!(a.put("k", "v", Some("quorum")).await.status, 200);
    let t = scrape(&a).await;
    assert!(value(&t, "tidedb_hints_stored_total").unwrap() >= 1.0);
    assert!(value(&t, "tidedb_hints_pending").unwrap() >= 1.0);
    c.restart(2).await;
    assert!(
        eventually(DEADLINE, || async {
            let t = scrape(&a).await;
            value(&t, "tidedb_hints_delivered_total").unwrap_or(0.0) >= 1.0
                && value(&t, "tidedb_hints_pending") == Some(0.0)
        })
        .await,
        "delivered hints should be counted and the backlog drained"
    );
    assert!(value(&scrape(&a).await, "tidedb_gossip_rounds_total").unwrap() > 0.0);
    c.shutdown().await;
}

#[tokio::test]
async fn flushes_and_disk_size_are_visible() {
    let c = TestCluster::start_with(1, |_, cfg| cfg.memtable_bytes = 64 * 1024).await;
    let api = c.client(0);
    for i in 0..300 {
        assert_eq!(
            api.put(&format!("key-{i}"), vec![b'x'; 1024], Some("one"))
                .await
                .status,
            200
        );
    }
    assert!(
        eventually(DEADLINE, || async {
            let t = scrape(&api).await;
            value(&t, "tidedb_storage_flushes_total").unwrap_or(0.0) >= 2.0
                && value(&t, "tidedb_storage_disk_bytes").unwrap_or(0.0) > 0.0
        })
        .await
    );
    c.shutdown().await;
}
