//! Tests that run the real `tidedb-server` binary: configuration, logs, exit codes and
//! graceful shutdown on SIGTERM.

mod common;

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::{Client, eventually};

const BIN: &str = env!("CARGO_BIN_EXE_tidedb-server");

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Server {
    child: Child,
    client: Client,
}

fn spawn(data_dir: &Path, extra: &[&str], env: &[(&str, String)]) -> (Child, u16) {
    let port = free_port();
    let peer = free_port();
    let mut cmd = Command::new(BIN);
    cmd.arg("--data-dir")
        .arg(data_dir)
        .args(["--peer-listen", &format!("127.0.0.1:{peer}")]);
    if !env.iter().any(|(k, _)| *k == "TIDEDB_LISTEN") && !extra.contains(&"--listen") {
        cmd.args(["--listen", &format!("127.0.0.1:{port}")]);
    }
    cmd.args(extra)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start tidedb-server");
    (child, port)
}

async fn start(data_dir: &Path, extra: &[&str]) -> Server {
    let (child, port) = spawn(data_dir, extra, &[]);
    let client = Client::new(format!("127.0.0.1:{port}"));
    let c = client.clone();
    assert!(
        eventually(Duration::from_secs(10), || {
            let c = c.clone();
            async move {
                c.try_get_path("/health/ready")
                    .await
                    .is_some_and(|r| r.status == 200)
            }
        })
        .await,
        "server did not become ready"
    );
    Server { child, client }
}

fn sigterm(child: &Child) {
    let status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
}

fn wait_exit(child: &mut Child, timeout: Duration) -> std::process::ExitStatus {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "process did not exit in {timeout:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Waits for a node that should refuse to start. If it is still running after 10 seconds it is
/// killed and the test fails, instead of waiting forever.
fn wait_refused(mut child: Child) -> std::process::Output {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the node kept running instead of refusing to start");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

#[tokio::test]
async fn invalid_replication_factor_fails_fast() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(BIN)
        .arg("--data-dir")
        .arg(dir.path())
        .args(["--replication-factor", "0"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("replication-factor"), "{stderr}");
}

#[tokio::test]
async fn tls_mode_without_its_files_exits_with_code_2() {
    let dir = tempfile::tempdir().unwrap();
    let ca = common::certs::TestCa::new();
    let (cert, key) = ca.node("node", &["127.0.0.1"]);
    let out = Command::new(BIN)
        .arg("--data-dir")
        .arg(dir.path())
        .args(["--tls", "all", "--tls-cert"])
        .arg(&cert)
        .arg("--tls-key")
        .arg(&key)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--tls-ca"), "{stderr}");
}

#[tokio::test]
async fn unreadable_tls_certificate_stops_the_node_before_it_listens() {
    let dir = tempfile::tempdir().unwrap();
    let ca = common::certs::TestCa::new();
    let (_, key) = ca.node("node", &["127.0.0.1"]);
    let missing = dir.path().join("missing.crt");
    let not_a_cert = dir.path().join("notes.txt");
    std::fs::write(&not_a_cert, "not a certificate\n").unwrap();
    for (cert, name) in [(&missing, "missing.crt"), (&not_a_cert, "notes.txt")] {
        let (child, port) = spawn(
            dir.path(),
            &[
                "--tls",
                "client",
                "--tls-cert",
                cert.to_str().unwrap(),
                "--tls-key",
                key.to_str().unwrap(),
            ],
            &[],
        );
        let out = wait_refused(child);
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("--tls-cert") && stderr.contains(name),
            "{stderr}"
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(!stdout.contains("TideDB node starting"), "{stdout}");
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
    }
}

/// A token file with one token per role; the token is `t-<role>`.
fn write_token_file(path: &Path, roles: &[&str]) {
    let lines: String = roles
        .iter()
        .map(|r| {
            let hash = tidedb_node::auth::hash_field(&format!("t-{r}"));
            format!("{r} {r} {hash}\n")
        })
        .collect();
    std::fs::write(path, lines).unwrap();
}

/// The JSON log lines of a process that has exited.
fn json_log(child: &mut Child) -> Vec<serde_json::Value> {
    BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map(|l| serde_json::from_str(&l.unwrap()).unwrap())
        .collect()
}

#[tokio::test]
async fn invalid_token_file_stops_the_node_before_it_listens() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("my-tokens");
    let ok = tidedb_node::auth::hash_field("t-app");
    let other = tidedb_node::auth::hash_field("t-boss");
    std::fs::write(
        &tokens,
        format!("# NAME ROLE HASH\napp write {ok}\nboss owner {other}\n"),
    )
    .unwrap();
    let (child, port) = spawn(
        &dir.path().join("data"),
        &["--auth-tokens", tokens.to_str().unwrap()],
        &[],
    );
    let out = wait_refused(child);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("--auth-tokens")
            && stderr.contains("my-tokens")
            && stderr.contains("line 3")
            && stderr.contains("'owner'"),
        "{stderr}"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("TideDB node starting"), "{stdout}");
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
}

#[tokio::test]
async fn token_file_others_may_change_stops_the_node_before_it_listens() {
    use std::os::unix::fs::PermissionsExt;
    // 0666: anyone may change it; 0664: its group may.
    for mode in [0o666, 0o664] {
        let dir = tempfile::tempdir().unwrap();
        let tokens = dir.path().join("open-tokens");
        write_token_file(&tokens, &["admin"]);
        std::fs::set_permissions(&tokens, std::fs::Permissions::from_mode(mode)).unwrap();
        let (child, port) = spawn(
            &dir.path().join("data"),
            &["--auth-tokens", tokens.to_str().unwrap()],
            &[],
        );
        let out = wait_refused(child);
        assert!(!out.status.success(), "mode {mode:o}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("--auth-tokens")
                && stderr.contains("open-tokens")
                && stderr.contains(&format!("mode {mode:04o}")),
            "{stderr}"
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(!stdout.contains("TideDB node starting"), "{stdout}");
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
    }
}

#[tokio::test]
async fn auth_without_tls_warns_about_what_stays_unprotected() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens");
    write_token_file(&tokens, &["admin"]);
    let mut s = start(
        &dir.path().join("data"),
        &[
            "--auth-tokens",
            tokens.to_str().unwrap(),
            "--log-format",
            "json",
        ],
    )
    .await;
    assert_eq!(s.client.get("k", None).await.status, 401);
    sigterm(&s.child);
    assert!(wait_exit(&mut s.child, Duration::from_secs(15)).success());
    let warnings: Vec<String> = json_log(&mut s.child)
        .into_iter()
        .filter(|l| l["level"] == "WARN")
        .map(|l| l["message"].as_str().unwrap().to_string())
        .collect();
    for expected in [
        "tokens travel in plain text",
        "the peer API is not authenticated",
    ] {
        assert!(
            warnings.iter().any(|w| w.contains(expected)),
            "no warning contains {expected:?}: {warnings:#?}"
        );
    }
}

#[tokio::test]
async fn broken_token_file_is_logged_and_the_previous_tokens_keep_working() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens");
    write_token_file(&tokens, &["monitor", "read"]);
    let mut s = start(
        &dir.path().join("data"),
        &[
            "--auth-tokens",
            tokens.to_str().unwrap(),
            "--log-format",
            "json",
        ],
    )
    .await;
    let addr = s.client.base.trim_start_matches("http://").to_string();
    let (read, monitor) = (
        Client::with_token(&addr, "t-read"),
        Client::with_token(&addr, "t-monitor"),
    );
    assert_eq!(read.get("k", None).await.status, 404);
    // Replace the file atomically with one whose second line is broken.
    let tmp = dir.path().join("tokens.new");
    std::fs::write(&tmp, "ops admin sha256:1234\n").unwrap();
    std::fs::rename(&tmp, &tokens).unwrap();
    assert!(
        eventually(Duration::from_secs(10), || {
            let monitor = monitor.clone();
            async move {
                let scrape = monitor.get_path("/metrics").await.text();
                common::sample(&scrape, "tidedb_auth_token_file_valid") == Some(0.0)
            }
        })
        .await,
        "the broken file was not noticed"
    );
    assert_eq!(
        read.get("k", None).await.status,
        404,
        "previous token refused"
    );
    sigterm(&s.child);
    assert!(wait_exit(&mut s.child, Duration::from_secs(15)).success());
    let errors: Vec<String> = json_log(&mut s.child)
        .into_iter()
        .filter(|l| l["level"] == "ERROR")
        .map(|l| l.to_string())
        .collect();
    assert_eq!(errors.len(), 1, "logged once: {errors:#?}");
    assert!(
        errors[0].contains("previous tokens stay in effect")
            && errors[0].contains(tokens.to_str().unwrap())
            && errors[0].contains("line 1"),
        "{}",
        errors[0]
    );
}

#[tokio::test]
async fn tls_key_other_users_can_read_stops_the_node_before_it_listens() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let ca = common::certs::TestCa::new();
    let (cert, key) = ca.node("node", &["127.0.0.1"]);
    for mode in [0o644, 0o640] {
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(mode)).unwrap();
        let (child, port) = spawn(
            dir.path(),
            &[
                "--tls",
                "client",
                "--tls-cert",
                cert.to_str().unwrap(),
                "--tls-key",
                key.to_str().unwrap(),
            ],
            &[],
        );
        let out = wait_refused(child);
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("--tls-key")
                && stderr.contains("node.key")
                && stderr.contains(&format!("mode {mode:04o}")),
            "{stderr}"
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(!stdout.contains("TideDB node starting"), "{stdout}");
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
    }
    // Restricted to its owner, the same key works.
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    let (mut child, port) = spawn(
        dir.path(),
        &[
            "--tls",
            "client",
            "--tls-cert",
            cert.to_str().unwrap(),
            "--tls-key",
            key.to_str().unwrap(),
        ],
        &[],
    );
    let https = Client::https(format!("127.0.0.1:{port}"), &ca.ca);
    assert!(
        eventually(Duration::from_secs(10), || {
            let https = https.clone();
            async move {
                https
                    .get_path_result("/health/ready")
                    .await
                    .is_ok_and(|r| r.status == 200)
            }
        })
        .await,
        "the node with a 0600 key did not serve HTTPS"
    );
    sigterm(&child);
    assert!(wait_exit(&mut child, Duration::from_secs(15)).success());
}

#[tokio::test]
async fn wrong_cluster_name_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = start(dir.path(), &["--cluster-name", "prod"]).await;
    sigterm(&s.child);
    assert!(wait_exit(&mut s.child, Duration::from_secs(15)).success());
    let (child, _) = spawn(dir.path(), &["--cluster-name", "staging"], &[]);
    let out = wait_refused(child);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("'prod'") && stderr.contains("'staging'"),
        "{stderr}"
    );
}

#[tokio::test]
async fn environment_configures_listen_address_and_flag_overrides_it() {
    let dir = tempfile::tempdir().unwrap();
    let env_port = free_port();
    let (mut child, _) = spawn(
        dir.path(),
        &[],
        &[("TIDEDB_LISTEN", format!("127.0.0.1:{env_port}"))],
    );
    let c = Client::new(format!("127.0.0.1:{env_port}"));
    assert!(
        eventually(Duration::from_secs(10), || async {
            c.try_get_path("/health/live").await.is_some()
        })
        .await,
        "node should listen on the TIDEDB_LISTEN port"
    );
    sigterm(&child);
    assert!(wait_exit(&mut child, Duration::from_secs(15)).success());

    let flag_port = free_port();
    let (mut child, _) = spawn(
        dir.path(),
        &["--listen", &format!("127.0.0.1:{flag_port}")],
        &[("TIDEDB_LISTEN", format!("127.0.0.1:{env_port}"))],
    );
    let c = Client::new(format!("127.0.0.1:{flag_port}"));
    assert!(
        eventually(Duration::from_secs(10), || async {
            c.try_get_path("/health/live").await.is_some()
        })
        .await,
        "the --listen flag should win over TIDEDB_LISTEN"
    );
    assert!(
        Client::new(format!("127.0.0.1:{env_port}"))
            .try_get_path("/health/live")
            .await
            .is_none()
    );
    sigterm(&child);
    assert!(wait_exit(&mut child, Duration::from_secs(15)).success());
}

#[tokio::test]
async fn json_logs_have_the_required_fields() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = start(
        dir.path(),
        &["--log-format", "json", "--memtable-bytes", "65536"],
    )
    .await;
    for i in 0..500 {
        s.client
            .put(&format!("key-{i}"), vec![b'x'; 200], None)
            .await;
    }
    sigterm(&s.child);
    let status = wait_exit(&mut s.child, Duration::from_secs(15));
    assert!(status.success());
    let stdout = BufReader::new(s.child.stdout.take().unwrap());
    let mut lines = 0;
    let mut messages = Vec::new();
    for line in stdout.lines() {
        let line = line.unwrap();
        let v: serde_json::Value =
            serde_json::from_str(&line).unwrap_or_else(|e| panic!("not JSON ({e}): {line}"));
        for field in ["timestamp", "level", "node_id", "message"] {
            assert!(
                v.get(field).is_some_and(|f| f.is_string()),
                "missing {field}: {line}"
            );
        }
        messages.push(v["message"].as_str().unwrap().to_string());
        lines += 1;
    }
    assert!(lines >= 3, "expected several log lines, got {lines}");
    for expected in [
        "TideDB node starting",
        "node is ready",
        "flushed memtable to SSTable",
        "shutdown complete",
    ] {
        assert!(
            messages.iter().any(|m| m.contains(expected)),
            "no log line contains {expected:?}: {messages:#?}"
        );
    }
}

#[tokio::test]
async fn sigterm_during_writes_loses_no_acknowledged_write() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = start(dir.path(), &[]).await;
    let stop = Arc::new(AtomicBool::new(false));
    let mut writers = Vec::new();
    for w in 0..8 {
        let c = s.client.clone();
        let stop = stop.clone();
        writers.push(tokio::spawn(async move {
            let mut acked = Vec::new();
            let mut i = 0;
            while !stop.load(Ordering::SeqCst) {
                let key = format!("w{w}-{i}");
                match c.try_put(&key, key.clone(), None).await {
                    Some(r) if r.status == 200 => acked.push(key),
                    Some(_) => {}
                    None => break, // connection refused: the server has stopped listening
                }
                i += 1;
            }
            acked
        }));
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    sigterm(&s.child);
    let status = tokio::task::spawn_blocking(move || {
        let status = wait_exit(&mut s.child, Duration::from_secs(20));
        (status, s)
    })
    .await
    .unwrap();
    stop.store(true, Ordering::SeqCst);
    let mut acked = Vec::new();
    for w in writers {
        acked.extend(w.await.unwrap());
    }
    assert_eq!(status.0.code(), Some(0), "exit code");
    assert!(
        acked.len() > 50,
        "only {} writes were acknowledged",
        acked.len()
    );

    let mut s = start(dir.path(), &[]).await;
    for key in &acked {
        let r = s.client.get(key, None).await;
        assert_eq!(
            r.status, 200,
            "acknowledged write {key} is missing after restart"
        );
        assert_eq!(r.body, key.as_bytes());
    }
    sigterm(&s.child);
    assert!(wait_exit(&mut s.child, Duration::from_secs(15)).success());
}

#[test]
fn configuration_reference_matches_the_binary() {
    let help = String::from_utf8(Command::new(BIN).arg("--help").output().unwrap().stdout).unwrap();
    let doc = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/operations.md"
    ))
    .unwrap();
    let flags = |text: &str, prefix: &str| -> std::collections::BTreeSet<String> {
        text.lines()
            .filter_map(|l| l.trim_start().strip_prefix(prefix))
            .filter_map(|rest| {
                rest.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
                    .next()
                    .map(str::to_string)
            })
            .filter(|f| !f.is_empty() && f != "help" && f != "version")
            .collect()
    };
    let in_help = flags(&help, "--");
    let in_doc = flags(&doc, "| `--");
    assert!(in_help.len() > 20, "{in_help:?}");
    assert_eq!(
        in_doc, in_help,
        "docs/operations.md and `tidedb-server --help` disagree"
    );
}
