//! Runs the real `tidedb` binary against in-process TideDB nodes.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tidedb_node::config::{TlsMode, WalSync};
use tidedb_node::{Config, RunningNode, StartOptions};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_tidedb");

struct Cluster {
    nodes: Vec<RunningNode>,
    _dirs: Vec<tempfile::TempDir>,
}

impl Cluster {
    async fn start(n: usize) -> Self {
        Self::start_with(n, |_, _| {}).await
    }

    /// Starts `n` nodes; `tweak(i, config)` can change each node's configuration.
    async fn start_with(n: usize, tweak: impl Fn(usize, &mut Config)) -> Self {
        let mut nodes: Vec<RunningNode> = Vec::new();
        let mut dirs = Vec::new();
        for _ in 0..n {
            let dir = tempfile::tempdir().unwrap();
            let mut c = Config::with_data_dir(dir.path());
            c.listen = "127.0.0.1:0".into();
            c.peer_listen = "127.0.0.1:0".into();
            c.wal_sync = WalSync::Interval;
            c.unsafe_no_fsync = true;
            c.gossip_interval_ms = 50;
            c.failure_timeout_ms = 600;
            c.repair_interval_secs = 0;
            // The benchmark test saturates the CPU; on shared CI runners an unoptimized build can
            // stall for more than the default 2 s, which would show up as timeouts.
            c.request_timeout_ms = 10_000;
            if let Some(first) = nodes.first() {
                c.seeds = vec![first.advertise.clone()];
            }
            tweak(nodes.len(), &mut c);
            let mut node = RunningNode::start(c, StartOptions::default())
                .await
                .unwrap();
            node.wait_started().await.unwrap();
            nodes.push(node);
            dirs.push(dir);
        }
        let cluster = Cluster { nodes, _dirs: dirs };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !cluster.converged() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "cluster did not converge"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        cluster
    }

    fn converged(&self) -> bool {
        self.nodes.iter().all(|n| {
            let view = n.node().unwrap().membership.view();
            view.len() == self.nodes.len() && view.iter().all(|m| m.status_str() == "up")
        })
    }

    fn addr(&self, i: usize) -> String {
        format!("http://{}", self.nodes[i].client_addr)
    }

    async fn shutdown(self) {
        for n in self.nodes {
            n.shutdown().await.unwrap();
        }
    }
}

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

async fn tidedb(node: &str, args: &[&str], stdin: Option<&[u8]>) -> Out {
    tidedb_env(node, args, stdin, &[]).await
}

/// Like `tidedb`, with extra environment variables. Variables the CLI reads are removed first,
/// so the caller's environment never leaks into a test.
async fn tidedb_env(node: &str, args: &[&str], stdin: Option<&[u8]>, env: &[(&str, &str)]) -> Out {
    let mut cmd = Command::new(BIN);
    cmd.arg("--node").arg(node).args(args);
    for var in [
        "TIDEDB_NODE",
        "TIDEDB_CA_CERT",
        "TIDEDB_TOKEN",
        "TIDEDB_TOKEN_FILE",
        "TIDEDB_TIMEOUT_MS",
    ] {
        cmd.env_remove(var);
    }
    cmd.envs(env.iter().copied());
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    if let Some(data) = stdin {
        let mut pipe = child.stdin.take().unwrap();
        pipe.write_all(data).await.unwrap();
        drop(pipe);
    }
    let out = child.wait_with_output().await.unwrap();
    Out {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

#[tokio::test]
async fn put_get_delete_round_trip() {
    let c = Cluster::start(1).await;
    let node = c.addr(0);
    let put = tidedb(&node, &["put", "greeting", "hello"], None).await;
    assert_eq!(put.code, 0, "{}", put.stderr);
    let get = tidedb(&node, &["get", "greeting"], None).await;
    assert_eq!((get.code, get.stdout.as_str()), (0, "hello"));
    let put = tidedb(
        &node,
        &["put", "from-stdin", "-", "--consistency", "all"],
        Some(b"piped\nvalue"),
    )
    .await;
    assert_eq!(put.code, 0, "{}", put.stderr);
    assert_eq!(
        tidedb(&node, &["get", "from-stdin"], None).await.stdout,
        "piped\nvalue"
    );
    assert_eq!(tidedb(&node, &["delete", "greeting"], None).await.code, 0);
    assert_eq!(tidedb(&node, &["get", "greeting"], None).await.code, 2);
    c.shutdown().await;
}

#[tokio::test]
async fn missing_key_exits_with_code_2() {
    let c = Cluster::start(1).await;
    let out = tidedb(&c.addr(0), &["get", "nothing-here"], None).await;
    assert_eq!(out.code, 2);
    assert!(out.stderr.contains("not found"), "{}", out.stderr);
    assert!(out.stdout.is_empty());
    c.shutdown().await;
}

#[tokio::test]
async fn unreachable_node_exits_with_code_1_and_names_the_address() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let addr = format!("http://127.0.0.1:{port}");
    let out = tidedb(&addr, &["get", "k"], None).await;
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains(&addr), "{}", out.stderr);
}

#[tokio::test]
async fn invalid_consistency_is_an_error() {
    let c = Cluster::start(1).await;
    let out = tidedb(&c.addr(0), &["put", "k", "v", "-c", "two"], None).await;
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("invalid_request")
            && out.stderr.contains("one, quorum, all, local_quorum"),
        "{}",
        out.stderr
    );
    c.shutdown().await;
}

#[tokio::test]
async fn cluster_status_shows_one_row_per_node() {
    let c = Cluster::start(3).await;
    let out = tidedb(&c.addr(1), &["cluster", "status"], None).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let lines: Vec<&str> = out.stdout.lines().collect();
    assert!(lines[0].contains("replication factor 3"), "{}", out.stdout);
    let header = lines.iter().position(|l| l.contains("NODE ID")).unwrap();
    for col in ["NODE ID", "ADDRESS", "REGION", "ZONE", "STATUS", "OWNS"] {
        assert!(lines[header].contains(col), "{}", lines[header]);
    }
    let rows: Vec<&&str> = lines[header + 1..]
        .iter()
        .filter(|l| !l.trim().is_empty())
        .collect();
    assert_eq!(rows.len(), 3, "{}", out.stdout);
    assert!(rows.iter().all(|r| r.contains(" up ")), "{}", out.stdout);
    assert!(
        rows.iter().all(|r| r.contains(" - ")),
        "no zone: {}",
        out.stdout
    );
    assert_eq!(
        rows.iter().filter(|r| r.starts_with('*')).count(),
        1,
        "the answering node is marked"
    );
    let json = tidedb(&c.addr(1), &["cluster", "status", "--json"], None).await;
    let v: serde_json::Value = serde_json::from_str(&json.stdout).unwrap();
    assert_eq!(v["members"].as_array().unwrap().len(), 3);
    c.shutdown().await;
}

#[tokio::test]
async fn cluster_status_shows_zones() {
    let zones = ["eu-west-1a", "eu-west-1b", "eu-west-1c"];
    let c = Cluster::start_with(3, |i, config| config.zone = zones[i].into()).await;
    let out = tidedb(&c.addr(2), &["cluster", "status"], None).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let lines: Vec<&str> = out.stdout.lines().collect();
    let header = lines.iter().position(|l| l.contains("NODE ID")).unwrap();
    let zone_col = lines[header].find("ZONE").unwrap();
    let status_col = lines[header].find("STATUS").unwrap();
    let mut shown: Vec<&str> = lines[header + 1..]
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l[zone_col..status_col].trim())
        .collect();
    shown.sort_unstable();
    assert_eq!(shown, zones, "{}", out.stdout);
    for (i, zone) in zones.iter().enumerate() {
        let id = c.nodes[i].node().unwrap().id.to_string();
        let row = lines
            .iter()
            .find(|l| l.contains(&id[..8]))
            .unwrap_or_else(|| panic!("no row for {id}: {}", out.stdout));
        assert_eq!(row[zone_col..status_col].trim(), *zone, "{}", out.stdout);
    }
    let json = tidedb(&c.addr(0), &["cluster", "status", "--json"], None).await;
    let v: serde_json::Value = serde_json::from_str(&json.stdout).unwrap();
    let mut from_json: Vec<&str> = v["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["zone"].as_str().unwrap())
        .collect();
    from_json.sort_unstable();
    assert_eq!(from_json, zones);
    c.shutdown().await;
}

#[tokio::test]
async fn cluster_status_shows_regions() {
    let places = [("eu", "a"), ("eu", "b"), ("us", "a")];
    let c = Cluster::start_with(3, |i, config| {
        config.region = places[i].0.into();
        config.zone = places[i].1.into();
        config.replication_factor = "eu=2,us=1".parse().unwrap();
    })
    .await;
    let out = tidedb(&c.addr(0), &["cluster", "status"], None).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let lines: Vec<&str> = out.stdout.lines().collect();
    assert!(
        lines[0].contains("replication factor eu=2,us=1"),
        "{}",
        out.stdout
    );
    let header = lines.iter().position(|l| l.contains("NODE ID")).unwrap();
    let region_col = lines[header].find("REGION").unwrap();
    let zone_col = lines[header].find("ZONE").unwrap();
    for (i, (region, zone)) in places.iter().enumerate() {
        let id = c.nodes[i].node().unwrap().id.to_string();
        let row = lines
            .iter()
            .find(|l| l.contains(&id[..8]))
            .unwrap_or_else(|| panic!("no row for {id}: {}", out.stdout));
        assert_eq!(row[region_col..zone_col].trim(), *region, "{}", out.stdout);
        assert!(row[zone_col..].starts_with(zone), "{}", out.stdout);
    }
    let json = tidedb(&c.addr(1), &["cluster", "status", "--json"], None).await;
    let v: serde_json::Value = serde_json::from_str(&json.stdout).unwrap();
    assert_eq!(v["replication"], "eu=2,us=1");
    let mut regions: Vec<&str> = v["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["region"].as_str().unwrap())
        .collect();
    regions.sort_unstable();
    assert_eq!(regions, ["eu", "eu", "us"]);
    c.shutdown().await;
}

#[tokio::test]
async fn local_quorum_from_the_cli() {
    let c = Cluster::start(3).await;
    let node = c.addr(1);
    let cl = ["--consistency", "local_quorum"];
    let put = tidedb(&node, &[&["put", "k", "v"][..], &cl].concat(), None).await;
    assert_eq!(put.code, 0, "{}", put.stderr);
    let get = tidedb(&node, &[&["get", "k"][..], &cl].concat(), None).await;
    assert_eq!((get.code, get.stdout.as_str()), (0, "v"), "{}", get.stderr);
    let delete = tidedb(&node, &[&["delete", "k"][..], &cl].concat(), None).await;
    assert_eq!(delete.code, 0, "{}", delete.stderr);
    assert_eq!(
        tidedb(&node, &[&["get", "k"][..], &cl].concat(), None)
            .await
            .code,
        2
    );
    c.shutdown().await;
}

#[tokio::test]
async fn cluster_repair_and_cleanup_report_results() {
    let c = Cluster::start(3).await;
    let node = c.addr(0);
    tidedb(&node, &["put", "k", "v"], None).await;
    let repair = tidedb(&node, &["cluster", "repair"], None).await;
    assert_eq!(repair.code, 0, "{}", repair.stderr);
    assert!(
        repair.stdout.contains("ranges compared") && repair.stdout.contains("0 errors"),
        "{}",
        repair.stdout
    );
    let cleanup = tidedb(&node, &["cluster", "cleanup"], None).await;
    assert_eq!(cleanup.code, 0, "{}", cleanup.stderr);
    assert!(
        cleanup.stdout.contains("records removed"),
        "{}",
        cleanup.stdout
    );
    let id = c.nodes[2].node_id.to_string();
    let remove = tidedb(&node, &["cluster", "remove", &id], None).await;
    assert_eq!(remove.code, 1, "removing a live node is refused");
    assert!(remove.stderr.contains("Decommission"), "{}", remove.stderr);
    c.shutdown().await;
}

#[tokio::test]
async fn bench_reports_throughput_latency_and_errors() {
    let c = Cluster::start(3).await;
    let nodes = format!("{},{},{}", c.addr(0), c.addr(1), c.addr(2));
    let out = tidedb(
        &c.addr(0),
        &[
            "bench",
            "--ops",
            "10000",
            "--concurrency",
            "32",
            "--write-ratio",
            "1.0",
            "--nodes",
            &nodes,
        ],
        None,
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    for expected in [
        "ops/s",
        "p50",
        "p95",
        "p99",
        "10000 writes",
        "errors:     0",
    ] {
        assert!(
            out.stdout.contains(expected),
            "missing {expected:?} in:\n{}",
            out.stdout
        );
    }
    let mixed = tidedb(
        &c.addr(0),
        &[
            "bench",
            "--ops",
            "2000",
            "--write-ratio",
            "0.5",
            "--keys",
            "100",
        ],
        None,
    )
    .await;
    assert!(mixed.stdout.contains("errors:     0"), "{}", mixed.stdout);
    c.shutdown().await;
}

#[tokio::test]
async fn health_reports_ready_or_fails() {
    let c = Cluster::start(1).await;
    let out = tidedb(&c.addr(0), &["health"], None).await;
    assert_eq!(
        (out.code, out.stdout.trim()),
        (0, "ready"),
        "{}",
        out.stderr
    );
    c.shutdown().await;
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let out = tidedb(&format!("127.0.0.1:{port}"), &["health"], None).await;
    assert_eq!(out.code, 1);
}

/// Runs `tidedb certs ...` (no node involved) and returns its output.
async fn certs(args: &[&str]) -> Out {
    let mut all = vec!["certs"];
    all.extend_from_slice(args);
    tidedb("127.0.0.1:1", &all, None).await
}

/// Creates a CA and one certificate per name in `dir` with `tidedb certs`, for 127.0.0.1.
async fn create_certs(dir: &Path, names: &[&str]) {
    let d = dir.to_str().unwrap();
    let out = certs(&["ca", "--out", d]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    for name in names {
        let out = certs(&[
            "node",
            "--ca",
            d,
            "--out",
            d,
            "--name",
            name,
            "--host",
            "127.0.0.1",
        ])
        .await;
        assert_eq!(out.code, 0, "{}", out.stderr);
    }
}

fn use_certs(c: &mut Config, mode: TlsMode, dir: &Path, name: &str) {
    c.tls = mode;
    c.tls_cert = Some(dir.join(format!("{name}.crt")));
    c.tls_key = Some(dir.join(format!("{name}.key")));
    c.tls_ca = Some(dir.join("ca.crt"));
}

#[tokio::test]
async fn https_node_with_a_private_ca() {
    let dir = tempfile::tempdir().unwrap();
    create_certs(dir.path(), &["n0"]).await;
    let c = Cluster::start_with(1, |_, cfg| {
        use_certs(cfg, TlsMode::Client, dir.path(), "n0")
    })
    .await;
    let node = format!("https://{}", c.nodes[0].client_addr);
    let ca = dir.path().join("ca.crt");
    let ca = ca.to_str().unwrap();
    let out = tidedb(&node, &["--ca-cert", ca, "put", "k", "v"], None).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let out = tidedb(&node, &["--ca-cert", ca, "get", "k"], None).await;
    assert_eq!((out.code, out.stdout.as_str()), (0, "v"), "{}", out.stderr);
    let out = tidedb(&node, &["get", "k"], None).await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert!(
        out.stderr.to_lowercase().contains("certificate"),
        "{}",
        out.stderr
    );
    // A plain address still means HTTP, which the TLS port refuses.
    let plain = c.nodes[0].client_addr.to_string();
    assert_eq!(
        tidedb(&plain, &["--ca-cert", ca, "get", "k"], None)
            .await
            .code,
        1
    );
    c.shutdown().await;
}

#[tokio::test]
async fn certificates_from_tidedb_certs_form_a_tls_cluster() {
    let dir = tempfile::tempdir().unwrap();
    create_certs(dir.path(), &["n0", "n1", "n2"]).await;
    for key in ["ca.key", "n0.key", "n1.key", "n2.key"] {
        let mode = std::fs::metadata(dir.path().join(key))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{key}");
    }
    let d = dir.path().to_str().unwrap();
    let again = certs(&["ca", "--out", d]).await;
    assert_eq!(again.code, 1);
    assert!(again.stderr.contains("already exists"), "{}", again.stderr);
    let again = certs(&[
        "node",
        "--ca",
        d,
        "--out",
        d,
        "--name",
        "n0",
        "--host",
        "127.0.0.1",
    ])
    .await;
    assert_eq!(again.code, 1);
    assert!(again.stderr.contains("already exists"), "{}", again.stderr);

    let c = Cluster::start_with(3, |i, cfg| {
        use_certs(cfg, TlsMode::All, dir.path(), &format!("n{i}"))
    })
    .await;
    let ca = dir.path().join("ca.crt");
    let ca = ca.to_str().unwrap();
    let node = |i: usize| format!("https://{}", c.nodes[i].client_addr);
    let out = tidedb(
        &node(0),
        &["--ca-cert", ca, "put", "-c", "all", "k", "v"],
        None,
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let out = tidedb(&node(2), &["--ca-cert", ca, "cluster", "status"], None).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(out.stdout.matches(" up ").count(), 3, "{}", out.stdout);
    c.shutdown().await;
}

#[tokio::test]
async fn certificate_validity_must_be_between_1_and_36500_days() {
    let dir = tempfile::tempdir().unwrap();
    for days in ["0", "36501"] {
        let out_dir = dir.path().join(format!("ca-{days}"));
        let out = certs(&["ca", "--out", out_dir.to_str().unwrap(), "--days", days]).await;
        assert_eq!(out.code, 1, "--days {days}");
        assert!(
            out.stderr.contains("--days must be between 1 and 36500"),
            "{}",
            out.stderr
        );
        assert!(!out_dir.exists(), "--days {days} wrote {out_dir:?}");
    }
    for days in ["1", "36500"] {
        let out_dir = dir.path().join(format!("ca-{days}"));
        let d = out_dir.to_str().unwrap();
        let out = certs(&["ca", "--out", d, "--days", days]).await;
        assert_eq!(out.code, 0, "--days {days}: {}", out.stderr);
        let out = certs(&[
            "node",
            "--ca",
            d,
            "--out",
            d,
            "--name",
            "n",
            "--host",
            "127.0.0.1",
            "--days",
            days,
        ])
        .await;
        assert_eq!(out.code, 0, "--days {days}: {}", out.stderr);
    }
    let d = dir.path().join("ca-1");
    let d = d.to_str().unwrap();
    let out = certs(&[
        "node",
        "--ca",
        d,
        "--out",
        d,
        "--name",
        "zero",
        "--host",
        "127.0.0.1",
        "--days",
        "0",
    ])
    .await;
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("--days must be between 1 and 36500"),
        "{}",
        out.stderr
    );
    assert!(!dir.path().join("ca-1/zero.key").exists());
    assert!(!dir.path().join("ca-1/zero.crt").exists());
}

/// Writes a token file with one token per role (the token is `t-<role>`) and returns its path.
fn token_file(dir: &Path, roles: &[&str]) -> std::path::PathBuf {
    let path = dir.join("tokens");
    let lines: String = roles
        .iter()
        .map(|r| {
            let hash = tidedb_node::auth::hash_field(&format!("t-{r}"));
            format!("{r} {r} {hash}\n")
        })
        .collect();
    std::fs::write(&path, lines).unwrap();
    path
}

#[tokio::test]
async fn cli_with_a_token() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = token_file(dir.path(), &["write"]);
    let c = Cluster::start_with(1, |_, cfg| cfg.auth_tokens = Some(tokens.clone())).await;
    let node = c.addr(0);
    let out = tidedb_env(
        &node,
        &["put", "k", "v"],
        None,
        &[("TIDEDB_TOKEN", "t-write")],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let file = dir.path().join("my.token");
    std::fs::write(&file, "t-write\n").unwrap();
    let file = file.to_str().unwrap();
    let out = tidedb(&node, &["--token-file", file, "get", "k"], None).await;
    assert_eq!((out.code, out.stdout.as_str()), (0, "v"), "{}", out.stderr);
    let out = tidedb_env(&node, &["get", "k"], None, &[("TIDEDB_TOKEN_FILE", file)]).await;
    assert_eq!((out.code, out.stdout.as_str()), (0, "v"), "{}", out.stderr);

    // Without a token: refused, with a hint.
    let out = tidedb(&node, &["get", "k"], None).await;
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("unauthorized (401)") && out.stderr.contains("TIDEDB_TOKEN"),
        "{}",
        out.stderr
    );
    // A wrong token, and too low a role.
    let out = tidedb_env(&node, &["get", "k"], None, &[("TIDEDB_TOKEN", "t-guess")]).await;
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("did not accept the token") && out.stderr.contains("invalid token"),
        "{}",
        out.stderr
    );
    let out = tidedb(&node, &["--token-file", file, "cluster", "repair"], None).await;
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("forbidden (403)"), "{}", out.stderr);
    // Both sources at once: refused before any request.
    let out = tidedb_env(
        &node,
        &["--token-file", file, "get", "k"],
        None,
        &[("TIDEDB_TOKEN", "t-write")],
    )
    .await;
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("not both"), "{}", out.stderr);
    // The benchmark sends the token too.
    let out = tidedb_env(
        &node,
        &["bench", "--ops", "50", "--concurrency", "2"],
        None,
        &[("TIDEDB_TOKEN", "t-write")],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stdout
            .lines()
            .any(|l| l.split_whitespace().eq(["errors:", "0"])),
        "{}",
        out.stdout
    );
    c.shutdown().await;
}

#[tokio::test]
async fn token_file_other_users_can_read_warns() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = token_file(dir.path(), &["read"]);
    let c = Cluster::start_with(1, |_, cfg| cfg.auth_tokens = Some(tokens.clone())).await;
    let node = c.addr(0);
    let file = dir.path().join("shared.token");
    std::fs::write(&file, "t-read\n").unwrap();
    let f = file.to_str().unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    let out = tidedb(&node, &["--token-file", f, "get", "nothing"], None).await;
    // 2: the key does not exist, so the token was accepted.
    assert_eq!(out.code, 2, "{}", out.stderr);
    assert!(
        out.stderr.contains("warning: --token-file")
            && out.stderr.contains("shared.token")
            && out.stderr.contains("mode 0644")
            && out.stderr.contains("chmod 600"),
        "{}",
        out.stderr
    );
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let out = tidedb(&node, &["--token-file", f, "get", "nothing"], None).await;
    assert_eq!(out.code, 2, "{}", out.stderr);
    assert!(!out.stderr.contains("warning"), "{}", out.stderr);
    c.shutdown().await;
}

#[tokio::test]
async fn empty_tidedb_token_counts_as_unset() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = token_file(dir.path(), &["write"]);
    let c = Cluster::start_with(1, |_, cfg| cfg.auth_tokens = Some(tokens.clone())).await;
    let node = c.addr(0);
    let file = dir.path().join("my.token");
    std::fs::write(&file, "t-write\n").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let f = file.to_str().unwrap();
    for empty in ["", "   "] {
        let env = [("TIDEDB_TOKEN", empty)];
        let out = tidedb_env(&node, &["--token-file", f, "put", "k", "v"], None, &env).await;
        assert_eq!(out.code, 0, "TIDEDB_TOKEN={empty:?}: {}", out.stderr);
        assert!(!out.stderr.contains("not both"), "{}", out.stderr);
        let out = tidedb_env(&node, &["get", "k"], None, &env).await;
        assert_eq!(out.code, 1, "TIDEDB_TOKEN={empty:?}");
        assert!(
            out.stderr.contains("unauthorized (401)") && out.stderr.contains("set TIDEDB_TOKEN"),
            "{}",
            out.stderr
        );
    }
    c.shutdown().await;
}

#[tokio::test]
async fn token_for_a_node() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("app.token");
    let f = file.to_str().unwrap();
    let create = [
        "token", "create", "--name", "app", "--role", "write", "--out", f,
    ];
    let out = tidedb("127.0.0.1:1", &create, None).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let token = std::fs::read_to_string(&file).unwrap().trim().to_string();
    assert!(token.starts_with("tdb_") && token.len() == 68, "{token}");
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(!out.stdout.contains(&token) && !out.stderr.contains(&token));
    let line = out.stdout.trim().to_string();
    assert_eq!(
        line,
        format!("app write {}", tidedb_node::auth::hash_field(&token))
    );

    // The printed line is all a node needs.
    let tokens = dir.path().join("tokens");
    std::fs::write(&tokens, format!("{line}\n")).unwrap();
    let c = Cluster::start_with(1, |_, cfg| cfg.auth_tokens = Some(tokens.clone())).await;
    let node = c.addr(0);
    let out = tidedb(&node, &["--token-file", f, "put", "k", "v"], None).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let out = tidedb(&node, &["--token-file", f, "cluster", "repair"], None).await;
    assert_eq!(out.code, 1, "a write token cannot run repairs");
    assert!(out.stderr.contains("needs admin"), "{}", out.stderr);

    // Never overwritten.
    let out = tidedb("127.0.0.1:1", &create, None).await;
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("already exists"), "{}", out.stderr);
    assert_eq!(std::fs::read_to_string(&file).unwrap().trim(), token);
    let bad = [
        "token", "create", "--name", "a b", "--role", "read", "--out", "/tmp/x",
    ];
    assert_eq!(tidedb("127.0.0.1:1", &bad, None).await.code, 1);
    c.shutdown().await;
}

#[tokio::test]
async fn metrics_command_prints_the_exposition() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = token_file(dir.path(), &["monitor"]);
    let c = Cluster::start_with(1, |_, cfg| cfg.auth_tokens = Some(tokens.clone())).await;
    let node = c.addr(0);
    let out = tidedb_env(&node, &["metrics"], None, &[("TIDEDB_TOKEN", "t-monitor")]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stdout.contains("# TYPE tidedb_ready gauge"),
        "{}",
        out.stdout
    );
    assert!(out.stdout.contains("\ntidedb_ready 1\n"), "{}", out.stdout);
    let out = tidedb(&node, &["metrics"], None).await;
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("unauthorized"), "{}", out.stderr);
    c.shutdown().await;
}

/// Writes 100 keys at `all` through node 0 (one with a value that is not UTF-8) and deletes
/// every tenth. Returns each live key with its value and timestamp.
async fn hundred_keys(c: &Cluster) -> std::collections::BTreeMap<String, (Vec<u8>, String)> {
    use tidedb_types::Consistency;
    let node = c.nodes[0].node().unwrap();
    let mut live = std::collections::BTreeMap::new();
    for i in 0..100 {
        let key = format!("item:{i}");
        let value = if i == 7 {
            vec![0xff, 0x00, b'\n', 0xfe]
        } else {
            format!("value {i}").into_bytes()
        };
        let out = node
            .write(
                key.clone().into_bytes(),
                Some(value.clone()),
                Consistency::All,
            )
            .await
            .unwrap();
        live.insert(key, (value, out.ts.to_string()));
    }
    for i in (0..100).step_by(10) {
        let key = format!("item:{i}");
        node.write(key.clone().into_bytes(), None, Consistency::All)
            .await
            .unwrap();
        live.remove(&key);
    }
    live
}

#[tokio::test]
async fn scan_exports_every_key() {
    use base64::Engine as _;
    let c = Cluster::start(3).await;
    let live = hundred_keys(&c).await;
    let node = c.addr(1);
    let out = tidedb(&node, &["scan", "--limit", "7"], None).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let lines: Vec<&str> = out.stdout.lines().collect();
    assert_eq!(lines.len(), 90);
    let mut seen = std::collections::BTreeMap::new();
    let mut order = Vec::new();
    for line in &lines {
        let record: serde_json::Value = serde_json::from_str(line).unwrap();
        let key = record["key"].as_str().unwrap().to_string();
        let value = base64::engine::general_purpose::STANDARD
            .decode(record["value"].as_str().unwrap())
            .unwrap();
        let ts = record["timestamp"].as_str().unwrap().to_string();
        order.push(key.clone());
        assert!(seen.insert(key, (value, ts)).is_none(), "{line} twice");
    }
    assert_eq!(seen, live);
    assert_eq!(
        seen["item:7"].0,
        vec![0xff, 0x00, b'\n', 0xfe],
        "binary values survive"
    );
    let keys_only = tidedb(&node, &["scan", "--keys-only", "--limit", "7"], None).await;
    assert_eq!(keys_only.code, 0, "{}", keys_only.stderr);
    assert_eq!(keys_only.stdout.lines().collect::<Vec<_>>(), order);
    // Invalid options are refused before or by the node.
    let out = tidedb(&node, &["scan", "--limit", "0"], None).await;
    assert_ne!(out.code, 0);
    let out = tidedb(&node, &["scan", "--cursor", "xyz"], None).await;
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("invalid_request"), "{}", out.stderr);
    c.shutdown().await;
}

#[tokio::test]
async fn keys_only_prints_binary_keys_in_base64() {
    use tidedb_types::Consistency;
    let c = Cluster::start(1).await;
    let node = c.nodes[0].node().unwrap();
    node.write(vec![0xff, b'k'], Some(b"v".to_vec()), Consistency::One)
        .await
        .unwrap();
    let out = tidedb(&c.addr(0), &["scan", "--keys-only"], None).await;
    assert_eq!(
        (out.code, out.stdout.as_str()),
        (0, "base64:/2s=\n"),
        "{}",
        out.stderr
    );
    c.shutdown().await;
}

#[tokio::test]
async fn failed_scan_prints_the_cursor_to_resume_from() {
    let c = Cluster::start(3).await;
    let live = hundred_keys(&c).await;
    let node = c.addr(0);
    // Node 0 cannot reach node 2, so a scan at `all` through node 0 fails.
    let coordinator = c.nodes[0].node().unwrap();
    let peer = coordinator
        .membership
        .peer_addr(c.nodes[2].node_id)
        .unwrap();
    coordinator.transport.block(&peer);
    let out = tidedb(
        &node,
        &["scan", "--consistency", "all", "--limit", "7"],
        None,
    )
    .await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert!(
        out.stderr.contains("insufficient_replicas"),
        "{}",
        out.stderr
    );
    let cursor = out
        .stderr
        .lines()
        .find_map(|l| l.strip_prefix("resume with --cursor "))
        .unwrap_or_else(|| panic!("no resume hint in {}", out.stderr))
        .to_string();
    let printed = out.stdout.lines().count();
    // Once node 2 is reachable again, the cursor continues where the scan stopped.
    coordinator.transport.unblock_all();
    let out = tidedb(
        &node,
        &["scan", "-c", "all", "--keys-only", "--cursor", &cursor],
        None,
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(printed + out.stdout.lines().count(), live.len());
    c.shutdown().await;
}

#[tokio::test]
async fn scan_failing_after_some_pages_keeps_the_printed_lines() {
    use axum::extract::RawQuery;
    use axum::http::StatusCode;
    // A node that serves one page, then fails.
    let app = axum::Router::new().route(
        "/v1/scan",
        axum::routing::get(|RawQuery(query): RawQuery| async move {
            let query = query.unwrap_or_default();
            if !query.contains("cursor=") {
                (
                    StatusCode::OK,
                    r#"{"records":[{"key":"a","value":"YQ==","timestamp":"1.0.1"},{"key":"b","value":"Yg==","timestamp":"2.0.1"}],"next":"00000000000000ff.62"}"#,
                )
            } else {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    r#"{"error":{"code":"insufficient_replicas","message":"scan of tokens 0000000000000100 to 00000000000fffff: 3 replicas required, 2 answered"}}"#,
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let out = tidedb(&addr, &["scan", "-c", "all"], None).await;
    assert_eq!(out.code, 1);
    assert_eq!(
        out.stdout,
        "{\"key\":\"a\",\"value\":\"YQ==\",\"timestamp\":\"1.0.1\"}\n{\"key\":\"b\",\"value\":\"Yg==\",\"timestamp\":\"2.0.1\"}\n"
    );
    assert!(
        out.stderr.contains("insufficient_replicas (503)")
            && out
                .stderr
                .ends_with("resume with --cursor 00000000000000ff.62\n"),
        "{}",
        out.stderr
    );
}
