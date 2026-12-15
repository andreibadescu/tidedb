//! `tidedb cluster snapshot` and `tidedb restore`: the real binary against in-process
//! clusters, a directory and an in-process S3-compatible server that checks every signature.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ring::{digest, hmac};
use tidedb_node::config::WalSync;
use tidedb_node::{Config, RunningNode, StartOptions};
use tidedb_types::Record;
use tokio::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_tidedb");
const DEADLINE: Duration = Duration::from_secs(10);

struct Cluster {
    nodes: Vec<Option<RunningNode>>,
    dirs: Vec<tempfile::TempDir>,
}

impl Cluster {
    async fn start(n: usize) -> Self {
        Self::start_with(n, |_| {}).await
    }

    async fn start_with(n: usize, tweak: impl Fn(&mut Config)) -> Self {
        let mut nodes: Vec<Option<RunningNode>> = Vec::new();
        let mut dirs = Vec::new();
        let mut seed: Option<String> = None;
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
            c.request_timeout_ms = 10_000;
            c.memtable_bytes = 64 * 1024;
            if let Some(s) = &seed {
                c.seeds = vec![s.clone()];
            }
            tweak(&mut c);
            let mut node = RunningNode::start(c, StartOptions::default())
                .await
                .unwrap();
            node.wait_started().await.unwrap();
            seed.get_or_insert(node.advertise.clone());
            nodes.push(Some(node));
            dirs.push(dir);
        }
        let cluster = Cluster { nodes, dirs };
        assert!(
            cluster.wait(|v| v.iter().all(|s| s == "up")).await,
            "cluster did not converge"
        );
        cluster
    }

    /// Waits until node 0's view of the statuses satisfies `f`.
    async fn wait(&self, f: impl Fn(&[String]) -> bool) -> bool {
        let deadline = tokio::time::Instant::now() + DEADLINE;
        loop {
            let ok = self.nodes.iter().flatten().all(|n| {
                let view = n.node().unwrap().membership.view();
                let statuses: Vec<String> =
                    view.iter().map(|m| m.status_str().to_string()).collect();
                view.len() == self.nodes.len() && f(&statuses)
            });
            if ok {
                return true;
            }
            if tokio::time::Instant::now() > deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn addr(&self, i: usize) -> String {
        format!("http://{}", self.nodes[i].as_ref().unwrap().client_addr)
    }

    fn id(&self, i: usize) -> String {
        self.nodes[i].as_ref().unwrap().node_id.to_string()
    }

    /// Names of the snapshots kept on node `i`.
    fn snapshots(&self, i: usize) -> Vec<String> {
        match std::fs::read_dir(self.dirs[i].path().join("snapshots")) {
            Ok(rd) => rd
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    async fn stop(&mut self, i: usize) {
        self.nodes[i].take().unwrap().shutdown().await.unwrap();
    }

    async fn shutdown(self) {
        for n in self.nodes.into_iter().flatten() {
            n.shutdown().await.unwrap();
        }
    }
}

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

/// Runs the binary with only the given environment variables of those the CLI reads.
async fn tidedb(node: &str, args: &[&str], env: &[(&str, &str)]) -> Out {
    let mut cmd = Command::new(BIN);
    cmd.arg("--node").arg(node).args(args);
    for var in [
        "TIDEDB_NODE",
        "TIDEDB_CA_CERT",
        "TIDEDB_TOKEN",
        "TIDEDB_TOKEN_FILE",
        "TIDEDB_TIMEOUT_MS",
        "TIDEDB_S3_ENDPOINT",
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SESSION_TOKEN",
        "AWS_REGION",
        "AWS_DEFAULT_REGION",
    ] {
        cmd.env_remove(var);
    }
    cmd.envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = cmd.output().await.unwrap();
    Out {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// A small HTTP client for the client API.
fn http(token: Option<&str>) -> reqwest::Client {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut b = reqwest::Client::builder();
    if let Some(t) = token {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {t}").parse().unwrap(),
        );
        b = b.default_headers(h);
    }
    b.build().unwrap()
}

/// What the cluster acknowledged: the latest value of each key (`None` for deleted) and its
/// timestamp.
type Expected = BTreeMap<String, (Option<String>, String)>;

/// Writes 300 keys, overwrites 100 and deletes 50, at quorum, through rotating nodes.
async fn write_data(c: &Cluster, token: Option<&str>) -> Expected {
    let client = http(token);
    let mut expected = Expected::new();
    let n = c.nodes.len();
    for i in 0..450usize {
        let (key, value) = match i {
            0..300 => (format!("user:{i}"), Some(format!("v1-{i}"))),
            300..400 => (format!("user:{}", i - 300), Some(format!("v2-{i}"))),
            _ => (format!("user:{}", i - 350), None),
        };
        let url = format!("{}/v1/kv/{key}?consistency=quorum", c.addr(i % n));
        let req = match &value {
            Some(v) => client.put(url).body(v.clone()),
            None => client.delete(url),
        };
        let resp = req.send().await.unwrap();
        assert_eq!(resp.status(), 200, "{key}");
        let body: serde_json::Value = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap();
        expected.insert(
            key,
            (value, body["timestamp"].as_str().unwrap().to_string()),
        );
    }
    expected
}

/// Reads every expected key from `node` and compares value and timestamp.
async fn check_reads(node: &str, expected: &Expected, token: Option<&str>) {
    let client = http(token);
    for (key, (value, ts)) in expected {
        let resp = client
            .get(format!("{node}/v1/kv/{key}?consistency=quorum"))
            .send()
            .await
            .unwrap();
        match value {
            Some(v) => {
                assert_eq!(resp.status(), 200, "{key}");
                let got_ts = resp.headers()["x-tidedb-timestamp"]
                    .to_str()
                    .unwrap()
                    .to_string();
                assert_eq!(&got_ts, ts, "{key}");
                assert_eq!(resp.text().await.unwrap(), *v, "{key}");
            }
            None => assert_eq!(resp.status(), 404, "{key} was deleted"),
        }
    }
}

#[derive(serde::Deserialize)]
struct Backup {
    cluster: String,
    replication_factor: usize,
    nodes: Vec<BackupNode>,
}

#[derive(serde::Deserialize)]
struct BackupNode {
    node_id: String,
    files: Vec<BackupFile>,
}

#[derive(serde::Deserialize)]
struct BackupFile {
    path: String,
    bytes: u64,
    sha256: String,
}

fn sha256_hex(data: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, data).as_ref())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The merged contents of a backup directory, newest version per key.
fn merged(dir: &Path, backup: &Backup) -> HashMap<String, Record> {
    let mut tables = Vec::new();
    for n in &backup.nodes {
        tables.extend(tidedb_storage::snapshot::open_tables(&dir.join(&n.node_id)).unwrap());
    }
    tidedb_storage::snapshot::merge_newest(&tables)
        .map(|r| {
            let r = r.unwrap();
            (String::from_utf8(r.key.clone()).unwrap(), r)
        })
        .collect()
}

async fn snapshot_to(c: &Cluster, dir: &Path, name: &str) -> PathBuf {
    let out = tidedb(
        &c.addr(0),
        &[
            "cluster",
            "snapshot",
            "--to",
            dir.to_str().unwrap(),
            "--name",
            name,
        ],
        &[],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    dir.join(name)
}

#[tokio::test]
async fn cluster_snapshot_to_a_directory() {
    let c = Cluster::start(3).await;
    let expected = write_data(&c, None).await;
    // Writes keep running during the backup.
    let node = c.addr(1);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = {
        let stop = stop.clone();
        tokio::spawn(async move {
            let client = http(None);
            let mut i = 0;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let url = format!("{node}/v1/kv/during:{i}");
                let _ = client.put(url).body("x").send().await;
                i += 1;
            }
            i
        })
    };
    let dir = tempfile::tempdir().unwrap();
    let out = tidedb(
        &c.addr(0),
        &[
            "cluster",
            "snapshot",
            "--to",
            dir.path().to_str().unwrap(),
            "--name",
            "b1",
        ],
        &[],
    )
    .await;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let during = writer.await.unwrap();
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stdout.contains("backup b1: 3 nodes"), "{}", out.stdout);
    assert!(during > 0, "writes ran during the backup");

    let root = dir.path().join("b1");
    let backup: Backup =
        serde_json::from_slice(&std::fs::read(root.join("backup.json")).unwrap()).unwrap();
    assert_eq!(
        (backup.cluster.as_str(), backup.replication_factor),
        ("tidedb", 3)
    );
    let mut ids: Vec<&str> = backup.nodes.iter().map(|n| n.node_id.as_str()).collect();
    ids.sort();
    let mut want: Vec<String> = (0..3).map(|i| c.id(i)).collect();
    want.sort();
    assert_eq!(ids, want);
    for n in &backup.nodes {
        assert_eq!(n.files[0].path, "MANIFEST");
        assert!(n.files.len() >= 2, "{} has SSTables", n.node_id);
        for f in &n.files {
            let data = std::fs::read(root.join(&n.node_id).join(&f.path)).unwrap();
            assert_eq!(data.len() as u64, f.bytes, "{}", f.path);
            assert_eq!(sha256_hex(&data), f.sha256, "{}", f.path);
        }
    }
    // Every write acknowledged before the backup started is in it, deletes included.
    let got = merged(&root, &backup);
    for (key, (value, ts)) in &expected {
        let r = got.get(key).unwrap_or_else(|| panic!("{key} is missing"));
        assert_eq!(r.ts.to_string(), *ts, "{key}");
        assert_eq!(
            r.value.as_deref(),
            value.as_deref().map(str::as_bytes),
            "{key}"
        );
    }
    assert_eq!(expected.values().filter(|(v, _)| v.is_none()).count(), 50);
    for i in 0..3 {
        assert!(
            c.snapshots(i).is_empty(),
            "node {i} keeps {:?}",
            c.snapshots(i)
        );
    }
    // The name is taken now.
    let again = tidedb(
        &c.addr(0),
        &[
            "cluster",
            "snapshot",
            "--to",
            dir.path().to_str().unwrap(),
            "--name",
            "b1",
        ],
        &[],
    )
    .await;
    assert_eq!(again.code, 1);
    assert!(again.stderr.contains("already exists"), "{}", again.stderr);
    c.shutdown().await;
}

#[tokio::test]
async fn cluster_snapshot_refuses_a_down_node() {
    let mut c = Cluster::start(3).await;
    write_data(&c, None).await;
    let down = c.id(2);
    c.stop(2).await;
    let deadline = tokio::time::Instant::now() + DEADLINE;
    while c.nodes[0]
        .as_ref()
        .unwrap()
        .node()
        .unwrap()
        .membership
        .view()
        .iter()
        .all(|m| m.status_str() != "down")
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "node 2 not seen down"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("backups");
    let out = tidedb(
        &c.addr(0),
        &["cluster", "snapshot", "--to", dest.to_str().unwrap()],
        &[],
    )
    .await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert!(
        out.stderr.contains(&down) && out.stderr.contains("is down"),
        "{}",
        out.stderr
    );
    assert!(!dest.exists(), "nothing written to the destination");
    for i in 0..2 {
        assert!(
            c.snapshots(i).is_empty(),
            "node {i} keeps {:?}",
            c.snapshots(i)
        );
    }
    c.shutdown().await;
}

#[tokio::test]
async fn unreachable_advertised_address_is_refused() {
    let c = Cluster::start_with(1, |cfg| cfg.advertise_client = Some("0.0.0.0:7070".into())).await;
    let dir = tempfile::tempdir().unwrap();
    let out = tidedb(
        &c.addr(0),
        &["cluster", "snapshot", "--to", dir.path().to_str().unwrap()],
        &[],
    )
    .await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert!(
        out.stderr.contains("0.0.0.0:7070") && out.stderr.contains("--advertise-client"),
        "{}",
        out.stderr
    );
    assert!(c.snapshots(0).is_empty());
    c.shutdown().await;
}

#[tokio::test]
async fn restore_into_a_new_cluster() {
    let source = Cluster::start(3).await;
    let expected = write_data(&source, None).await;
    let dir = tempfile::tempdir().unwrap();
    let backup = snapshot_to(&source, dir.path(), "b1").await;
    source.shutdown().await;

    let target = Cluster::start(4).await;
    let out = tidedb(
        &target.addr(2),
        &["restore", "--from", backup.to_str().unwrap()],
        &[],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stdout
            .contains("loaded 300 records (50 of them deletes) at all"),
        "{}",
        out.stdout
    );
    assert!(out.stdout.contains("verified 300 keys"), "{}", out.stdout);
    for i in 0..4 {
        check_reads(&target.addr(i), &expected, None).await;
    }
    target.shutdown().await;
}

#[tokio::test]
async fn damaged_backup_is_refused() {
    let source = Cluster::start(1).await;
    write_data(&source, None).await;
    let dir = tempfile::tempdir().unwrap();
    let backup = snapshot_to(&source, dir.path(), "b1").await;
    let id = source.id(0);
    source.shutdown().await;
    let sst_dir = backup.join(&id).join("sst");
    let sst = std::fs::read_dir(&sst_dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut data = std::fs::read(&sst).unwrap();
    data[10] ^= 1;
    std::fs::write(&sst, data).unwrap();

    let target = Cluster::start(1).await;
    let out = tidedb(
        &target.addr(0),
        &["restore", "--from", backup.to_str().unwrap()],
        &[],
    )
    .await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    let name = sst.file_name().unwrap().to_str().unwrap();
    assert!(
        out.stderr.contains(name)
            && out.stderr.contains("SHA-256")
            && out.stderr.contains("nothing was loaded"),
        "{}",
        out.stderr
    );
    let stats = target.nodes[0]
        .as_ref()
        .unwrap()
        .node()
        .unwrap()
        .storage
        .stats();
    assert_eq!(
        (stats.sstables, stats.memtable_bytes),
        (0, 0),
        "no record was loaded"
    );
    target.shutdown().await;
}

#[tokio::test]
async fn verification_finds_changed_keys() {
    let source = Cluster::start(3).await;
    write_data(&source, None).await;
    let dir = tempfile::tempdir().unwrap();
    let backup = snapshot_to(&source, dir.path(), "b1").await;
    source.shutdown().await;
    let target = Cluster::start(3).await;
    let from = backup.to_str().unwrap();
    let out = tidedb(&target.addr(0), &["restore", "--from", from], &[]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);

    let client = http(None);
    let node = target.addr(1);
    client
        .put(format!("{node}/v1/kv/user:200?consistency=all"))
        .body("changed")
        .send()
        .await
        .unwrap();
    client
        .delete(format!("{node}/v1/kv/user:201?consistency=all"))
        .send()
        .await
        .unwrap();
    let out = tidedb(
        &target.addr(0),
        &["restore", "--from", from, "--verify-only"],
        &[],
    )
    .await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert!(
        out.stderr.contains("2 of 300 keys differ"),
        "{}",
        out.stderr
    );
    assert!(
        out.stderr.contains("\"user:200\"") && out.stderr.contains("\"user:201\": missing"),
        "{}",
        out.stderr
    );
    assert!(
        !out.stdout.contains("loaded"),
        "--verify-only loads nothing: {}",
        out.stdout
    );
    target.shutdown().await;
}

#[tokio::test]
async fn missing_credentials() {
    let c = Cluster::start(1).await;
    let out = tidedb(
        &c.addr(0),
        &["cluster", "snapshot", "--to", "s3://backups/x"],
        &[],
    )
    .await;
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("AWS_ACCESS_KEY_ID"), "{}", out.stderr);
    let out = tidedb(
        &c.addr(0),
        &["cluster", "snapshot", "--to", "s3://backups/x"],
        &[("AWS_ACCESS_KEY_ID", "AKIDTEST")],
    )
    .await;
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("AWS_SECRET_ACCESS_KEY"),
        "{}",
        out.stderr
    );
    assert!(c.snapshots(0).is_empty(), "no node took a snapshot");
    c.shutdown().await;
}

// --- An S3-compatible server for the tests -------------------------------------------------

const ACCESS_KEY: &str = "AKIDTEST";
const SECRET_KEY: &str = "test-secret-not-real";

#[derive(Default)]
struct S3State {
    objects: HashMap<String, Vec<u8>>,
    /// Keys in the order they were written.
    puts: Vec<String>,
    /// Requests whose signature did not verify, or that carried the TideDB token.
    rejected: Vec<String>,
    requests: usize,
    /// If set, a `GET` of any other key answers these bytes, signed or not (a store that
    /// would hand out whatever a crafted `backup.json` asks for).
    answer_any: Option<Vec<u8>>,
}

/// Checks an AWS Signature Version 4 the way a server does, written independently of the
/// CLI's signer.
fn check_signature(
    method: &str,
    path: &str,
    query: &str,
    headers: &axum::http::HeaderMap,
    body: &[u8],
) -> Result<(), String> {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .ok_or("no Authorization header")?;
    let rest = auth.strip_prefix("AWS4-HMAC-SHA256 ").ok_or("not SigV4")?;
    let mut parts = HashMap::new();
    for p in rest.split(", ") {
        let (k, v) = p.split_once('=').ok_or("bad Authorization")?;
        parts.insert(k, v);
    }
    let cred: Vec<&str> = parts["Credential"].split('/').collect();
    if cred.len() != 5 || cred[0] != ACCESS_KEY || cred[3] != "s3" || cred[4] != "aws4_request" {
        return Err(format!("bad credential scope {}", parts["Credential"]));
    }
    let (date, region) = (cred[1], cred[2]);
    let signed = parts["SignedHeaders"];
    let mut canonical_headers = String::new();
    for name in signed.split(';') {
        let v = headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .ok_or(format!("signed header {name} missing"))?;
        canonical_headers.push_str(&format!("{name}:{}\n", v.trim()));
    }
    for required in ["host", "x-amz-date", "x-amz-content-sha256"] {
        if !signed.split(';').any(|h| h == required) {
            return Err(format!("{required} is not signed"));
        }
    }
    let payload = headers["x-amz-content-sha256"].to_str().unwrap();
    if payload != "UNSIGNED-PAYLOAD" && payload != sha256_hex(body) {
        return Err("payload hash does not match the body".into());
    }
    let amz_date = headers["x-amz-date"].to_str().unwrap();
    if !amz_date.starts_with(date) {
        return Err("x-amz-date does not match the scope".into());
    }
    let canonical = format!("{method}\n{path}\n{query}\n{canonical_headers}\n{signed}\n{payload}");
    let scope = format!("{date}/{region}/s3/aws4_request");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical.as_bytes())
    );
    let mut key = format!("AWS4{SECRET_KEY}").into_bytes();
    for part in [date, region, "s3", "aws4_request"] {
        key = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &key), part.as_bytes())
            .as_ref()
            .to_vec();
    }
    let want =
        hex(hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &key), to_sign.as_bytes()).as_ref());
    if want != parts["Signature"] {
        return Err("signature does not match".into());
    }
    Ok(())
}

async fn s3_server() -> (String, Arc<Mutex<S3State>>) {
    use axum::body::Bytes;
    use axum::http::{HeaderMap, Method, StatusCode, Uri};
    let state = Arc::new(Mutex::new(S3State::default()));
    let st = state.clone();
    let app = axum::Router::new().fallback(
        move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
            let st = st.clone();
            async move {
                let path = uri.path().to_string();
                let mut s = st.lock().unwrap();
                s.requests += 1;
                let token_seen = headers
                    .values()
                    .any(|v| v.to_str().is_ok_and(|v| v.contains("t-admin")));
                if token_seen {
                    s.rejected
                        .push(format!("{method} {path}: carried the TideDB token"));
                    return (StatusCode::FORBIDDEN, Vec::new());
                }
                let key = path.trim_start_matches('/').to_string();
                if method == Method::GET
                    && !s.objects.contains_key(&key)
                    && let Some(data) = &s.answer_any
                {
                    return (StatusCode::OK, data.clone());
                }
                if let Err(e) = check_signature(
                    method.as_str(),
                    &path,
                    uri.query().unwrap_or(""),
                    &headers,
                    &body,
                ) {
                    s.rejected.push(format!("{method} {path}: {e}"));
                    let xml = format!(
                        "<Error><Code>SignatureDoesNotMatch</Code><Message>{e}</Message></Error>"
                    );
                    return (StatusCode::FORBIDDEN, xml.into_bytes());
                }
                match method {
                    Method::PUT => {
                        s.objects.insert(key.clone(), body.to_vec());
                        s.puts.push(key);
                        (StatusCode::OK, Vec::new())
                    }
                    Method::GET => match s.objects.get(&key) {
                        Some(data) => (StatusCode::OK, data.clone()),
                        None => (
                            StatusCode::NOT_FOUND,
                            b"<Error><Code>NoSuchKey</Code></Error>".to_vec(),
                        ),
                    },
                    _ => (StatusCode::METHOD_NOT_ALLOWED, Vec::new()),
                }
            }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), state)
}

#[tokio::test]
async fn cluster_snapshot_to_object_storage() {
    let tokens_dir = tempfile::tempdir().unwrap();
    let tokens = tokens_dir.path().join("tokens");
    std::fs::write(
        &tokens,
        format!("admin admin {}\n", tidedb_node::auth::hash_field("t-admin")),
    )
    .unwrap();
    let auth = |c: &mut Config| c.auth_tokens = Some(tokens.clone());
    let source = Cluster::start_with(3, auth).await;
    let expected = write_data(&source, Some("t-admin")).await;
    let (endpoint, s3) = s3_server().await;
    let env = [
        ("TIDEDB_TOKEN", "t-admin"),
        ("AWS_ACCESS_KEY_ID", ACCESS_KEY),
        ("AWS_SECRET_ACCESS_KEY", SECRET_KEY),
        ("AWS_REGION", "eu-west-1"),
        ("TIDEDB_S3_ENDPOINT", endpoint.as_str()),
    ];
    let out = tidedb(
        &source.addr(0),
        &[
            "cluster",
            "snapshot",
            "--to",
            "s3://backups/tidedb/prod",
            "--name",
            "b1",
        ],
        &env,
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stdout.contains("at s3://backups/tidedb/prod/b1"),
        "{}",
        out.stdout
    );
    {
        let s = s3.lock().unwrap();
        assert!(s.rejected.is_empty(), "{:?}", s.rejected);
        assert_eq!(s.puts.last().unwrap(), "backups/tidedb/prod/b1/backup.json");
        assert!(s.puts.iter().filter(|k| k.ends_with(".sst")).count() >= 3);
        assert!(
            s.puts
                .iter()
                .all(|k| k.starts_with("backups/tidedb/prod/b1/"))
        );
    }
    for i in 0..3 {
        assert!(source.snapshots(i).is_empty());
    }
    source.shutdown().await;

    let target = Cluster::start_with(4, auth).await;
    let work = tempfile::tempdir().unwrap();
    let out = tidedb(
        &target.addr(0),
        &[
            "restore",
            "--from",
            "s3://backups/tidedb/prod/b1",
            "--work-dir",
            work.path().to_str().unwrap(),
        ],
        &env,
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(
        std::fs::read_dir(work.path()).unwrap().count(),
        0,
        "the downloaded files are deleted"
    );
    assert!(out.stdout.contains("verified 300 keys"), "{}", out.stdout);
    check_reads(&target.addr(3), &expected, Some("t-admin")).await;
    {
        let s = s3.lock().unwrap();
        assert!(s.rejected.is_empty(), "{:?}", s.rejected);
        assert!(
            s.requests > s.puts.len(),
            "the restore downloaded from the server"
        );
    }
    target.shutdown().await;
}

// --- Crafted backup.json -------------------------------------------------------------------

/// No node listens here: a restore that is refused before loading never connects.
const NO_NODE: &str = "http://127.0.0.1:1";
const NODE_ID: &str = "0b6d3f1e-8c2a-4f5e-9d71-2a4c6e8f0a1b";

/// A `backup.json` with one node and the given files, each claimed to be empty.
fn crafted_backup(node_id: &str, paths: &[&str]) -> Vec<u8> {
    let files: Vec<serde_json::Value> = paths
        .iter()
        .map(|p| serde_json::json!({ "path": p, "bytes": 0, "sha256": "0".repeat(64) }))
        .collect();
    serde_json::to_vec(&serde_json::json!({
        "format": 1,
        "name": "b1",
        "created_ms": 0,
        "cluster": "tidedb",
        "replication_factor": 1,
        "tidedb_version": "test",
        "nodes": [{ "node_id": node_id, "address": "127.0.0.1:7070", "files": files }],
    }))
    .unwrap()
}

/// Every entry of `dir`, recursively, relative to it.
fn tree(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            out.push(p.strip_prefix(dir).unwrap().display().to_string());
            if p.is_dir() && !p.is_symlink() {
                todo.push(p);
            }
        }
    }
    out.sort();
    out
}

#[tokio::test]
async fn crafted_backup_json_is_refused_in_a_directory() {
    let tmp = tempfile::tempdir().unwrap();
    // A file next to the backup that the restore must never read; its SHA-256 would show in a
    // "does not match" error.
    let victim = tmp.path().join("victim");
    std::fs::create_dir(&victim).unwrap();
    std::fs::write(victim.join("MANIFEST"), b"not part of the backup").unwrap();
    let secret = sha256_hex(b"not part of the backup");
    let backup = tmp.path().join("backup");
    std::fs::create_dir_all(backup.join(NODE_ID)).unwrap();
    let abs_node = victim.display().to_string();
    let abs_file = victim.join("MANIFEST").display().to_string();
    let cases: Vec<(&str, Vec<&str>)> = vec![
        ("../victim", vec!["MANIFEST"]),
        (abs_node.as_str(), vec!["MANIFEST"]),
        ("x/../../victim", vec!["MANIFEST"]),
        (".", vec!["victim/MANIFEST"]),
        ("..", vec!["victim/MANIFEST"]),
        ("node-1", vec!["MANIFEST"]),
        (NODE_ID, vec!["../../victim/MANIFEST", "MANIFEST"]),
        (NODE_ID, vec![abs_file.as_str(), "MANIFEST"]),
        (NODE_ID, vec!["sst/../../../victim/MANIFEST", "MANIFEST"]),
        (NODE_ID, vec!["sst/sub/000001.sst", "MANIFEST"]),
        (NODE_ID, vec!["sst//000001.sst", "MANIFEST"]),
    ];
    for (node_id, paths) in &cases {
        std::fs::write(backup.join("backup.json"), crafted_backup(node_id, paths)).unwrap();
        let out = tidedb(
            NO_NODE,
            &["restore", "--from", backup.to_str().unwrap()],
            &[],
        )
        .await;
        assert_eq!(out.code, 1, "{node_id:?} {paths:?}: {}", out.stdout);
        assert!(
            !out.stderr.contains(&secret),
            "{node_id:?} {paths:?}: the digest of a file outside the backup: {}",
            out.stderr
        );
        assert!(out.stdout.is_empty(), "{}", out.stdout);
        assert!(
            out.stderr
                .contains("is not a valid backup; nothing was read or loaded")
                && (out.stderr.contains("invalid node ID") || out.stderr.contains("invalid file")),
            "{node_id:?} {paths:?}: {}",
            out.stderr
        );
    }

    // Valid names, but the node's directory is a link to the other directory: refused by
    // the containment check, again without reading the file.
    let linked = "ffffffff-0000-4000-8000-000000000000";
    std::os::unix::fs::symlink(&victim, backup.join(linked)).unwrap();
    std::fs::write(
        backup.join("backup.json"),
        crafted_backup(linked, &["MANIFEST"]),
    )
    .unwrap();
    let out = tidedb(
        NO_NODE,
        &["restore", "--from", backup.to_str().unwrap()],
        &[],
    )
    .await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert!(
        out.stderr
            .contains("is not a file inside the backup directory"),
        "{}",
        out.stderr
    );
    assert!(!out.stderr.contains(&secret), "{}", out.stderr);
    assert_eq!(
        std::fs::read(victim.join("MANIFEST")).unwrap(),
        b"not part of the backup"
    );
}

#[tokio::test]
async fn crafted_backup_json_is_refused_from_object_storage() {
    let (endpoint, s3) = s3_server().await;
    // The store hands out bytes for any key, so nothing but the CLI's own check stands
    // between a crafted name and a file written outside the work directory.
    s3.lock().unwrap().answer_any = Some(b"object bytes".to_vec());
    let env = [
        ("AWS_ACCESS_KEY_ID", ACCESS_KEY),
        ("AWS_SECRET_ACCESS_KEY", SECRET_KEY),
        ("TIDEDB_S3_ENDPOINT", endpoint.as_str()),
    ];
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let abs = tmp.path().join("abs").display().to_string();
    let abs_file = tmp.path().join("abs-file").display().to_string();
    // Seen from <work>/tidedb-restore-.../, `../../x` is <tmp>/x.
    let cases: Vec<(&str, Vec<&str>)> = vec![
        ("../../escaped", vec!["MANIFEST"]),
        (abs.as_str(), vec!["MANIFEST"]),
        ("x/../../../escaped", vec!["MANIFEST"]),
        ("..", vec!["../escaped"]),
        ("node-1", vec!["MANIFEST"]),
        (NODE_ID, vec!["../../../escaped", "MANIFEST"]),
        (NODE_ID, vec![abs_file.as_str(), "MANIFEST"]),
        (NODE_ID, vec!["sst/../../../../escaped", "MANIFEST"]),
        (NODE_ID, vec!["sst/sub/000001.sst", "MANIFEST"]),
    ];
    for (node_id, paths) in &cases {
        let before = {
            let mut s = s3.lock().unwrap();
            s.objects.insert(
                "backups/b1/backup.json".into(),
                crafted_backup(node_id, paths),
            );
            s.requests
        };
        let out = tidedb(
            NO_NODE,
            &[
                "restore",
                "--from",
                "s3://backups/b1",
                "--work-dir",
                work.to_str().unwrap(),
            ],
            &env,
        )
        .await;
        assert_eq!(out.code, 1, "{node_id:?} {paths:?}: {}", out.stdout);
        assert_eq!(
            tree(tmp.path()),
            vec!["work".to_string()],
            "{node_id:?} {paths:?}: no file or directory was created ({})",
            out.stderr
        );
        assert_eq!(
            s3.lock().unwrap().requests - before,
            1,
            "{node_id:?} {paths:?}: only backup.json was fetched ({})",
            out.stderr
        );
        assert!(
            out.stderr
                .contains("is not a valid backup; nothing was read or loaded")
                && (out.stderr.contains("invalid node ID") || out.stderr.contains("invalid file")),
            "{node_id:?} {paths:?}: {}",
            out.stderr
        );
    }
    assert!(s3.lock().unwrap().rejected.is_empty());
}

#[tokio::test]
async fn sstable_missing_from_backup_json_is_refused() {
    let source = Cluster::start(1).await;
    write_data(&source, None).await;
    let dir = tempfile::tempdir().unwrap();
    let backup = snapshot_to(&source, dir.path(), "b1").await;
    source.shutdown().await;
    // Drop one SSTable from backup.json: its file is still there and the MANIFEST names it,
    // but no SHA-256 vouches for it.
    let mut json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(backup.join("backup.json")).unwrap()).unwrap();
    let files = json["nodes"][0]["files"].as_array_mut().unwrap();
    assert!(files.len() >= 2, "{files:?}");
    let dropped = files.pop().unwrap()["path"].as_str().unwrap().to_string();
    std::fs::write(
        backup.join("backup.json"),
        serde_json::to_vec(&json).unwrap(),
    )
    .unwrap();
    let out = tidedb(
        NO_NODE,
        &["restore", "--from", backup.to_str().unwrap()],
        &[],
    )
    .await;
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert!(
        out.stderr.contains(&format!(
            "names {dropped}, which backup.json does not list; nothing was loaded"
        )),
        "{}",
        out.stderr
    );
}

/// A node that answers the cluster status, snapshot and download requests with the given
/// node ID and file list, and any file with the same bytes.
async fn fake_node(node_id: &'static str, files: &'static [&'static str]) -> String {
    use axum::http::{Method, StatusCode, Uri};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let address = addr.clone();
    let app = axum::Router::new().fallback(move |method: Method, uri: Uri| {
        let address = address.clone();
        async move {
            let info = serde_json::json!({
                "node_id": node_id,
                "name": "b1",
                "created_ms": 0,
                "files": files.iter().map(|p| serde_json::json!({ "path": p, "bytes": 5 })).collect::<Vec<_>>(),
            });
            let body = match (method, uri.path()) {
                (Method::GET, "/v1/cluster") => serde_json::json!({
                    "cluster_name": "tidedb",
                    "replication_factor": 1,
                    "vnodes": 8,
                    "node_id": node_id,
                    "members": [{
                        "node_id": node_id,
                        "address": address,
                        "peer_address": address,
                        "status": "up",
                        "generation": 1,
                        "positions": 8,
                        "ring_share": 100.0,
                    }],
                })
                .to_string(),
                (Method::POST, "/v1/admin/snapshots") => info.to_string(),
                (Method::DELETE, _) => "{}".to_string(),
                _ => "bytes".to_string(),
            };
            (StatusCode::OK, body)
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn snapshot_refuses_crafted_names_from_a_node() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("backups");
    // Seen from <dest>/b1/, `../../x` is <tmp>/x.
    let node = fake_node("../../escaped", &["MANIFEST"]).await;
    let out = tidedb(
        &node,
        &[
            "cluster",
            "snapshot",
            "--to",
            dest.to_str().unwrap(),
            "--name",
            "b1",
        ],
        &[],
    )
    .await;
    assert_eq!(
        tree(tmp.path()),
        Vec::<String>::new(),
        "nothing was written: {}{}",
        out.stdout,
        out.stderr
    );
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert!(
        out.stderr.contains("invalid node ID \"../../escaped\""),
        "{}",
        out.stderr
    );

    let node = fake_node(NODE_ID, &["MANIFEST", "../../../escaped"]).await;
    let out = tidedb(
        &node,
        &[
            "cluster",
            "snapshot",
            "--to",
            dest.to_str().unwrap(),
            "--name",
            "b1",
        ],
        &[],
    )
    .await;
    assert_eq!(
        tree(tmp.path()),
        vec!["backups".to_string(), "backups/b1".to_string()],
        "only the claimed, empty backup directory: {}{}",
        out.stdout,
        out.stderr
    );
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert!(
        out.stderr.contains("invalid file \"../../../escaped\""),
        "{}",
        out.stderr
    );
}
