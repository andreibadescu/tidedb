//! Authentication of client requests with bearer tokens (`--auth-tokens`).

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::cluster::TestCluster;
use common::{Client, eventually, sample, test_config};
use tidedb_node::auth::hash_field;
use tidedb_node::{Config, RunningNode, StartOptions};

/// Longer than the 5 seconds the spec allows for noticing a changed token file, so a slow
/// machine does not make the test flaky; the tests also check the time it actually took.
const DEADLINE: Duration = Duration::from_secs(10);

/// One token per role, named after it; the token is `t-<role>`.
fn token_file(roles: &[&str]) -> String {
    roles
        .iter()
        .map(|r| format!("{r} {r} {}\n", hash_field(&format!("t-{r}"))))
        .collect()
}

/// Replaces the file the way an operator should: write a new file, then rename it over the old.
fn replace(path: &Path, content: &str) {
    let tmp = path.with_extension("new");
    std::fs::write(&tmp, content).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}

struct AuthNode {
    node: RunningNode,
    tokens: PathBuf,
    _dir: tempfile::TempDir,
}

impl AuthNode {
    async fn start(file: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let tokens = dir.path().join("tokens");
        std::fs::write(&tokens, file).unwrap();
        let mut config = test_config(&dir.path().join("data"));
        config.auth_tokens = Some(tokens.clone());
        Self {
            node: start(config).await,
            tokens,
            _dir: dir,
        }
    }

    fn client(&self, token: &str) -> Client {
        Client::with_token(self.node.client_addr, token)
    }

    fn anonymous(&self) -> Client {
        Client::new(self.node.client_addr)
    }

    fn failures(&self, reason: &str) -> u64 {
        self.node.shared().metrics.auth_failures.get(&[reason])
    }
}

async fn start(config: Config) -> RunningNode {
    let mut node = RunningNode::start(config, StartOptions::default())
        .await
        .unwrap();
    node.wait_started().await.unwrap();
    node
}

#[tokio::test]
async fn open_without_a_token_file() {
    let dir = tempfile::tempdir().unwrap();
    let node = start(test_config(dir.path())).await;
    let c = Client::new(node.client_addr);
    assert_eq!(c.put("k", "v", None).await.status, 200);
    assert_eq!(c.get("k", None).await.body, b"v");
    assert_eq!(c.delete("k", None).await.status, 200);
    assert_eq!(c.get_path("/v1/cluster").await.status, 200);
    assert_eq!(c.post("/v1/admin/repair").await.status, 202);
    let scrape = c.get_path("/metrics").await;
    assert_eq!(scrape.status, 200);
    assert!(!scrape.text().contains("tidedb_auth_"), "{}", scrape.text());
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn health_stays_open() {
    let n = AuthNode::start(&token_file(&["admin"])).await;
    let c = n.anonymous();
    assert_eq!(c.get_path("/health/live").await.status, 200);
    assert_eq!(c.get_path("/health/ready").await.status, 200);
    assert_eq!(n.failures("missing"), 0);
    n.node.shutdown().await.unwrap();
}

#[tokio::test]
async fn other_methods_on_the_health_paths_need_a_token() {
    let n = AuthNode::start(&token_file(&["monitor"])).await;
    // Only GET and HEAD are probes; any other method is treated like an unknown path.
    assert_eq!(n.anonymous().post("/health/live").await.status, 401);
    assert_eq!(n.client("t-monitor").post("/health/live").await.status, 405);
    assert_eq!(n.failures("missing"), 1);
    n.node.shutdown().await.unwrap();
}

#[tokio::test]
async fn request_without_a_token_is_refused_and_not_written() {
    let n = AuthNode::start(&token_file(&["admin"])).await;
    let anon = n.anonymous();
    let r = anon
        .http
        .put(format!("{}/v1/kv/k", anon.base))
        .body("v")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 401);
    assert_eq!(
        r.headers()
            .get("www-authenticate")
            .map(|v| v.to_str().unwrap()),
        Some("Bearer realm=\"tidedb\"")
    );
    let body: serde_json::Value = serde_json::from_slice(&r.bytes().await.unwrap()).unwrap();
    assert_eq!(body["error"]["code"], "unauthorized", "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("missing bearer token"),
        "{body}"
    );
    // The handler never ran: nothing was written and no request was counted.
    assert_eq!(n.client("t-admin").get("k", Some("all")).await.status, 404);
    let scrape = n.client("t-admin").get_path("/metrics").await.text();
    assert_eq!(
        sample(&scrape, "tidedb_requests_total{op=\"put\",status=\"ok\"}"),
        None
    );
    // Unknown endpoints need a token too, before they say 404.
    assert_eq!(anon.get_path("/v1/nothing").await.status, 401);
    assert_eq!(
        n.client("t-admin").get_path("/v1/nothing").await.status,
        404
    );
    n.node.shutdown().await.unwrap();
}

#[tokio::test]
async fn unknown_token_is_refused() {
    let n = AuthNode::start(&token_file(&["admin"])).await;
    for token in ["t-nobody", "T-ADMIN", "t-admin2"] {
        let r = n.client(token).get("k", None).await;
        assert_eq!((r.status, r.error_code()), (401, "unauthorized".into()));
        assert!(r.text().contains("invalid token"), "{}", r.text());
    }
    assert_eq!(n.failures("invalid"), 3);
    n.node.shutdown().await.unwrap();
}

#[tokio::test]
async fn roles_limit_what_a_token_can_do() {
    let n = AuthNode::start(&token_file(&["monitor", "read", "write", "admin"])).await;
    n.client("t-admin").put("k", "v", None).await;
    // (request, the lowest role that may make it)
    let requests = [
        "metrics", "cluster", "get", "scan", "put", "delete", "repair",
    ];
    let lowest = [
        "monitor", "monitor", "read", "read", "write", "write", "admin",
    ];
    let roles = ["monitor", "read", "write", "admin"];
    for (rank, role) in roles.iter().enumerate() {
        let c = n.client(&format!("t-{role}"));
        for (request, needed) in requests.iter().zip(lowest) {
            let r = match *request {
                "metrics" => c.get_path("/metrics").await,
                "cluster" => c.get_path("/v1/cluster").await,
                "get" => c.get("k", None).await,
                "scan" => {
                    let r = c.get_path("/v1/scan?limit=10").await;
                    if r.status == 200 {
                        assert_eq!(r.json()["records"][0]["key"], "k", "{role} scan");
                    }
                    r
                }
                "put" => c.put("k", "v", None).await,
                "delete" => c.delete("other", None).await,
                _ => c.post("/v1/admin/repair").await,
            };
            let allowed = rank >= roles.iter().position(|r| *r == needed).unwrap();
            if allowed {
                assert!(
                    r.status < 300,
                    "{role} {request}: {} {}",
                    r.status,
                    r.text()
                );
            } else {
                assert_eq!(
                    r.status,
                    403,
                    "{role} {request} should be refused: {}",
                    r.text()
                );
                assert_eq!(r.error_code(), "forbidden", "{role} {request}");
                let message = r.json()["error"]["message"].as_str().unwrap().to_string();
                assert!(
                    message.contains(&format!("has the role {role}"))
                        && message.ends_with(&format!("needs {needed}")),
                    "{message}"
                );
            }
        }
    }
    // monitor: 5 refused, read: 3, write: 1, admin: 0.
    assert_eq!(n.failures("forbidden"), 9);
    // An endpoint that does not exist needs a token of any role, then answers 404.
    assert_eq!(
        n.client("t-monitor").get_path("/v1/nothing").await.status,
        404
    );
    n.node.shutdown().await.unwrap();
}

#[tokio::test]
async fn authenticated_cluster_replicates() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens");
    std::fs::write(&tokens, token_file(&["read", "write"])).unwrap();
    let cluster = TestCluster::start_with(3, |_, c| c.auth_tokens = Some(tokens.clone())).await;
    let addr = |i: usize| cluster.nodes[i].as_ref().unwrap().client_addr;
    let w = Client::with_token(addr(0), "t-write");
    assert_eq!(w.put("user:1", "Ada", Some("all")).await.status, 200);
    let r = Client::with_token(addr(2), "t-read")
        .get("user:1", Some("all"))
        .await;
    assert_eq!((r.status, r.body.as_slice()), (200, b"Ada".as_slice()));
    assert_eq!(
        Client::new(addr(1)).get("user:1", None).await.status,
        401,
        "every node checks tokens"
    );
    cluster.shutdown().await;
}

#[tokio::test]
async fn token_revoked_without_a_restart() {
    let n = AuthNode::start(&token_file(&["read", "write"])).await;
    assert_eq!(n.client("t-read").get("k", None).await.status, 404);
    let changed = std::time::Instant::now();
    // Revoke `read`, add `admin`.
    replace(&n.tokens, &token_file(&["write", "admin"]));
    let (old, new) = (n.client("t-read"), n.client("t-admin"));
    assert!(
        eventually(DEADLINE, || {
            let (old, new) = (old.clone(), new.clone());
            async move {
                old.get("k", None).await.status == 401 && new.get("k", None).await.status == 404
            }
        })
        .await,
        "the token file change was not applied"
    );
    let took = changed.elapsed();
    assert!(took < Duration::from_secs(5), "took {took:?}");
    assert_eq!(n.client("t-write").put("k", "v", None).await.status, 200);
    n.node.shutdown().await.unwrap();
}

#[tokio::test]
async fn authentication_metrics_are_exported() {
    let n = AuthNode::start(&token_file(&["monitor", "read"])).await;
    let monitor = n.client("t-monitor");
    let scrape = monitor.get_path("/metrics").await.text();
    for reason in ["missing", "invalid", "forbidden"] {
        let series = format!("tidedb_auth_failures_total{{reason=\"{reason}\"}}");
        assert_eq!(sample(&scrape, &series), Some(0.0), "{scrape}");
    }
    assert_eq!(n.anonymous().get("k", None).await.status, 401);
    assert_eq!(n.client("t-wrong").get("k", None).await.status, 401);
    assert_eq!(n.client("t-read").put("k", "v", None).await.status, 403);
    let scrape = monitor.get_path("/metrics").await.text();
    assert!(scrape.contains("# TYPE tidedb_auth_failures_total counter"));
    for reason in ["missing", "invalid", "forbidden"] {
        let series = format!("tidedb_auth_failures_total{{reason=\"{reason}\"}}");
        assert_eq!(sample(&scrape, &series), Some(1.0), "{reason}: {scrape}");
    }
    assert_eq!(sample(&scrape, "tidedb_auth_token_file_valid"), Some(1.0));

    // A broken file is ignored: the gauge drops to 0 and the old tokens keep working.
    replace(&n.tokens, "monitor monitor not-a-hash\n");
    assert!(
        eventually(DEADLINE, || {
            let monitor = monitor.clone();
            async move {
                let scrape = monitor.get_path("/metrics").await.text();
                sample(&scrape, "tidedb_auth_token_file_valid") == Some(0.0)
            }
        })
        .await,
        "tidedb_auth_token_file_valid did not become 0"
    );
    assert_eq!(n.client("t-read").get("k", None).await.status, 404);
    n.node.shutdown().await.unwrap();
}

#[tokio::test]
async fn snapshot_and_load_endpoints_need_the_admin_role() {
    let n = AuthNode::start(&token_file(&["monitor", "read", "write", "admin"])).await;
    let body = r#"{"name":"nightly"}"#;
    let load = postcard::to_allocvec(&Vec::<tidedb_types::Record>::new()).unwrap();
    for token in ["t-monitor", "t-read", "t-write"] {
        let c = n.client(token);
        assert_eq!(
            c.post_body("/v1/admin/snapshots", body).await.status,
            403,
            "{token}"
        );
        assert_eq!(
            c.get_path("/v1/admin/snapshots").await.status,
            403,
            "{token}"
        );
        assert_eq!(
            c.get_path("/v1/admin/snapshots/nightly/MANIFEST")
                .await
                .status,
            403,
            "{token}"
        );
        assert_eq!(
            c.delete_path("/v1/admin/snapshots/nightly").await.status,
            403,
            "{token}"
        );
        assert_eq!(
            c.post_body("/v1/admin/load", load.clone()).await.status,
            403,
            "{token}"
        );
    }
    assert_eq!(
        n.anonymous().get_path("/v1/admin/snapshots").await.status,
        401
    );
    let admin = n.client("t-admin");
    assert_eq!(
        admin.post_body("/v1/admin/snapshots", body).await.status,
        201
    );
    assert_eq!(
        admin
            .get_path("/v1/admin/snapshots/nightly/MANIFEST")
            .await
            .status,
        200
    );
    assert_eq!(admin.post_body("/v1/admin/load", load).await.status, 200);
    assert_eq!(
        admin
            .delete_path("/v1/admin/snapshots/nightly")
            .await
            .status,
        200
    );
}
