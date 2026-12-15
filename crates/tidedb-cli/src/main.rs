//! `tidedb`: command-line client for TideDB.
//!
//! Exit codes: 0 success, 1 error (including an unreachable node), 2 key not found.

mod backup;
mod bench;
mod certs;
mod s3;
mod token;

use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, anyhow};
use clap::{Args, Parser, Subcommand};
use tidedb_types::api::{ClusterStatus, ErrorResponse, ScanResponse};

#[derive(Parser)]
#[command(
    name = "tidedb",
    version,
    about = "Command-line client for the TideDB database",
    max_term_width = 100
)]
struct Cli {
    /// Node to talk to (client API address).
    #[arg(
        long,
        global = true,
        env = "TIDEDB_NODE",
        default_value = "http://127.0.0.1:7070"
    )]
    node: String,

    /// Request timeout.
    #[arg(
        long,
        global = true,
        env = "TIDEDB_TIMEOUT_MS",
        default_value_t = 10_000
    )]
    timeout_ms: u64,

    /// CA certificate(s), PEM, to trust for https:// nodes in addition to the system's.
    #[arg(long, global = true, env = "TIDEDB_CA_CERT")]
    ca_cert: Option<PathBuf>,

    /// File with the token to send to nodes that require one. Alternatively set TIDEDB_TOKEN to
    /// the token itself (not both).
    #[arg(long, global = true, env = "TIDEDB_TOKEN_FILE")]
    token_file: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Args, Clone)]
struct Level {
    /// Consistency level: one, quorum, all or local_quorum [default: quorum].
    #[arg(long, short = 'c')]
    consistency: Option<String>,
}

#[derive(Subcommand)]
enum Command {
    /// Store a value. Use `-` as the value to read it from stdin.
    Put {
        key: String,
        value: String,
        #[command(flatten)]
        level: Level,
    },
    /// Print a value to stdout (exit code 2 if the key does not exist).
    Get {
        key: String,
        #[command(flatten)]
        level: Level,
    },
    /// Delete a key.
    Delete {
        key: String,
        #[command(flatten)]
        level: Level,
    },
    /// Print every key of the cluster, in token order (which looks random), a page at a time:
    /// one JSON line per key, {"key", "value" (base64), "timestamp"}, or one key per line.
    Scan {
        /// Print only the keys, one per line (a key that is not UTF-8 as `base64:` and its
        /// base64).
        #[arg(long)]
        keys_only: bool,
        /// Records per page, 1 to 10000.
        #[arg(long, default_value_t = 1_000, value_parser = clap::value_parser!(u32).range(1..=10_000))]
        limit: u32,
        /// Continue from this cursor, as printed when a scan fails.
        #[arg(long)]
        cursor: Option<String>,
        #[command(flatten)]
        level: Level,
    },
    /// Inspect and operate the cluster.
    #[command(subcommand)]
    Cluster(ClusterCommand),
    /// Check that the node is ready (exit code 0) or not (exit code 1).
    Health,
    /// Run a load test and report throughput and latency percentiles.
    Bench(bench::BenchArgs),
    /// Print the node's Prometheus metrics.
    Metrics,
    /// Create a CA and node certificates for TLS (no node needed).
    #[command(subcommand)]
    Certs(certs::CertsCommand),
    /// Create tokens for nodes started with --auth-tokens (no node needed).
    #[command(subcommand)]
    Token(token::TokenCommand),
    /// Load a backup made with `cluster snapshot` into the target node's cluster, then read
    /// every key back and compare it with the backup.
    Restore(backup::RestoreArgs),
}

#[derive(Subcommand)]
enum ClusterCommand {
    /// Show the members of the cluster as seen by the target node.
    Status {
        /// Print the raw JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Run anti-entropy repair on the target node now.
    Repair,
    /// Delete data the target node no longer replicates (after adding nodes).
    Cleanup,
    /// Make the target node hand over its data and leave the cluster.
    Decommission,
    /// Remove a dead node from the cluster (run against any live node).
    Remove { node_id: String },
    /// Back up every node: take a snapshot on each and copy the files to a directory or to
    /// object storage (s3://bucket/prefix).
    Snapshot(backup::SnapshotArgs),
}

/// The outcome of a command, mapped onto the process exit code.
enum Outcome {
    Ok,
    NotFound(String),
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli).await {
        Ok(Outcome::Ok) => ExitCode::SUCCESS,
        Ok(Outcome::NotFound(msg)) => {
            eprintln!("{msg}");
            ExitCode::from(2)
        }
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

pub fn base_url(node: &str) -> String {
    let node = node.trim_end_matches('/');
    if node.starts_with("http://") || node.starts_with("https://") {
        node.to_string()
    } else {
        format!("http://{node}")
    }
}

/// The token to send: `TIDEDB_TOKEN`, or the content of `--token-file`, without surrounding
/// whitespace. Both at once is an error, so a stale variable never silently wins. An empty (or
/// whitespace-only) `TIDEDB_TOKEN` counts as unset, so `TIDEDB_TOKEN=` in an environment file
/// means "no token".
pub fn token(token_file: Option<&Path>) -> anyhow::Result<Option<String>> {
    let from_env = std::env::var("TIDEDB_TOKEN")
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    match (from_env, token_file) {
        (Some(_), Some(_)) => {
            anyhow::bail!("set either TIDEDB_TOKEN or --token-file (TIDEDB_TOKEN_FILE), not both")
        }
        (Some(t), None) => Ok(Some(t)),
        (None, Some(path)) => {
            let text = read_token_file(path)
                .with_context(|| format!("cannot read --token-file {}", path.display()))?;
            let t = text.trim();
            anyhow::ensure!(!t.is_empty(), "--token-file {} is empty", path.display());
            Ok(Some(t.to_string()))
        }
        (None, None) => Ok(None),
    }
}

/// True if a file with this mode and owner can be read by users other than its owner. The rule
/// the node applies to TLS keys: no access for other users, and none for the group unless the
/// file is owned by root (Kubernetes mounts Secret files as root with the pod's group).
pub fn readable_by_others(mode: u32, owner_uid: u32) -> bool {
    let group_read_allowed = if owner_uid == 0 { 0o040 } else { 0 };
    mode & 0o077 & !group_read_allowed != 0
}

/// Reads the token file, warning on stderr (and continuing) when other users can read it.
fn read_token_file(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    let mut file = std::fs::File::open(path)?;
    let meta = file.metadata()?;
    if readable_by_others(meta.mode(), meta.uid()) {
        eprintln!(
            "warning: --token-file {} can be read by other users (mode {:04o}); restrict it with chmod 600",
            path.display(),
            meta.mode() & 0o7777
        );
    }
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(text)
}

/// An HTTP client builder for the given base URLs. A client that only talks plain HTTP gets a
/// TLS configuration that trusts nothing, so it never loads the system's certificates (the
/// container image has none). HTTPS verifies servers against the system's certificates plus
/// the CA certificates in `ca_cert`. With a token, every request carries
/// `Authorization: Bearer <token>`.
pub fn http_builder(
    bases: &[String],
    ca_cert: Option<&Path>,
    token: Option<&str>,
) -> anyhow::Result<reqwest::ClientBuilder> {
    // reqwest is built without a default TLS provider; use ring, like the server. rustls marks
    // ring deprecated for its lack of post-quantum key exchange (see the add-tls design).
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut builder = reqwest::Client::builder();
    if let Some(token) = token {
        let mut value = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
            .context("the token contains characters that cannot be sent in a header")?;
        // Never shown in debug output or logs.
        value.set_sensitive(true);
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::AUTHORIZATION, value);
        builder = builder.default_headers(headers);
    }
    if !bases.iter().any(|b| b.starts_with("https://")) {
        let plain = rustls::ClientConfig::builder()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
        return Ok(builder.tls_backend_preconfigured(plain));
    }
    let Some(path) = ca_cert else {
        return Ok(builder);
    };
    let pem =
        std::fs::read(path).with_context(|| format!("cannot read --ca-cert {}", path.display()))?;
    let certs = reqwest::Certificate::from_pem_bundle(&pem)
        .with_context(|| format!("cannot parse --ca-cert {}", path.display()))?;
    anyhow::ensure!(
        !certs.is_empty(),
        "--ca-cert {} contains no PEM certificate",
        path.display()
    );
    Ok(builder.tls_certs_merge(certs))
}

/// Builds the client. Building fails for HTTPS when the system has no CA certificates (as in
/// the container image) and no --ca-cert is given; say how to fix that.
pub fn build_client(builder: reqwest::ClientBuilder) -> anyhow::Result<reqwest::Client> {
    builder.build().map_err(|e| {
        anyhow!(
            "cannot set up the HTTP client: {}; for https:// nodes, give the CA certificate with --ca-cert",
            root_cause(&e)
        )
    })
}

/// Percent-encodes a key for use as one URL path segment.
pub fn encode_key(key: &str) -> String {
    key.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b':' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub fn kv_url(base: &str, key: &str, consistency: Option<&str>) -> String {
    let mut url = format!("{base}/v1/kv/{}", encode_key(key));
    if let Some(c) = consistency {
        url.push_str("?consistency=");
        url.push_str(c);
    }
    url
}

struct Api {
    http: reqwest::Client,
    base: String,
    /// Whether a token was sent, for the hint on a 401 answer.
    has_token: bool,
}

impl Api {
    async fn send(&self, req: reqwest::RequestBuilder) -> anyhow::Result<(u16, Vec<u8>)> {
        let resp = req.send().await.map_err(|e| {
            anyhow!(
                "cannot reach TideDB node at {}: {}",
                self.base,
                root_cause(&e)
            )
        })?;
        let status = resp.status().as_u16();
        let body = resp
            .bytes()
            .await
            .with_context(|| format!("reading the response from {}", self.base))?;
        Ok((status, body.to_vec()))
    }

    async fn admin(&self, path: &str) -> anyhow::Result<serde_json::Value> {
        let (status, body) = self
            .send(self.http.post(format!("{}{path}", self.base)))
            .await?;
        if status >= 400 {
            return Err(self.error(status, &body));
        }
        Ok(serde_json::from_slice(&body)?)
    }

    /// The node's error answer as an error, with a hint on how to fix a 401.
    fn error(&self, status: u16, body: &[u8]) -> anyhow::Error {
        let e = api_error(status, body);
        match (status, self.has_token) {
            (401, false) => {
                e.context("this node requires a token: set TIDEDB_TOKEN or --token-file")
            }
            (401, true) => e.context("the node did not accept the token"),
            _ => e,
        }
    }
}

fn root_cause(e: &(dyn std::error::Error + 'static)) -> String {
    let mut cur = e;
    while let Some(next) = cur.source() {
        cur = next;
    }
    cur.to_string()
}

fn api_error(status: u16, body: &[u8]) -> anyhow::Error {
    match serde_json::from_slice::<ErrorResponse>(body) {
        Ok(e) => anyhow!("{} ({status}): {}", e.error.code, e.error.message),
        Err(_) => anyhow!("HTTP {status}: {}", String::from_utf8_lossy(body)),
    }
}

async fn run(cli: Cli) -> anyhow::Result<Outcome> {
    let timeout = Duration::from_millis(cli.timeout_ms);
    let base = base_url(&cli.node);
    let ca_cert = cli.ca_cert.as_deref();
    let command = match cli.command {
        Command::Certs(cmd) => return certs::run(cmd).map(|()| Outcome::Ok),
        Command::Token(cmd) => return token::run(cmd).map(|()| Outcome::Ok),
        other => other,
    };
    let token = token(cli.token_file.as_deref())?;
    if let Command::Bench(args) = command {
        bench::run(args, &cli.node, ca_cert, token.as_deref(), timeout).await?;
        return Ok(Outcome::Ok);
    }
    // Backups: the destination is checked (and object storage credentials read) before any
    // node is asked for anything. Files can be large, so there is no total timeout, only one
    // per read.
    let backup_location = match &command {
        Command::Cluster(ClusterCommand::Snapshot(a)) => Some(&a.to),
        Command::Restore(a) => Some(&a.from),
        _ => None,
    };
    if let Some(location) = backup_location {
        let s3 = match &command {
            Command::Cluster(ClusterCommand::Snapshot(a)) => a.s3.clone(),
            Command::Restore(a) => a.s3.clone(),
            _ => unreachable!(),
        };
        let location = backup::Location::parse(location, &s3, ca_cert, timeout)?;
        let nodes = backup::Nodes {
            http: build_client(
                http_builder(std::slice::from_ref(&base), ca_cert, token.as_deref())?
                    .connect_timeout(Duration::from_secs(3))
                    .read_timeout(timeout),
            )?,
            base: base.clone(),
            has_token: token.is_some(),
        };
        match command {
            Command::Cluster(ClusterCommand::Snapshot(args)) => {
                backup::snapshot(&nodes, location, args).await?
            }
            Command::Restore(args) => backup::restore(&nodes, location, args).await?,
            _ => unreachable!(),
        }
        return Ok(Outcome::Ok);
    }
    let http = build_client(
        http_builder(std::slice::from_ref(&base), ca_cert, token.as_deref())?
            .timeout(timeout)
            .connect_timeout(Duration::from_secs(3)),
    )?;
    let api = Api {
        http,
        base: base.clone(),
        has_token: token.is_some(),
    };
    match command {
        Command::Put { key, value, level } => {
            let value = if value == "-" {
                let mut buf = Vec::new();
                std::io::stdin()
                    .read_to_end(&mut buf)
                    .context("reading the value from stdin")?;
                buf
            } else {
                value.into_bytes()
            };
            let (status, body) = api
                .send(
                    api.http
                        .put(kv_url(&base, &key, level.consistency.as_deref()))
                        .body(value),
                )
                .await?;
            if status >= 400 {
                return Err(api.error(status, &body));
            }
            let resp: serde_json::Value = serde_json::from_slice(&body)?;
            eprintln!(
                "ok: timestamp {} ({} replicas acknowledged)",
                resp["timestamp"].as_str().unwrap_or("?"),
                resp["acks"]
            );
            Ok(Outcome::Ok)
        }
        Command::Get { key, level } => {
            let (status, body) = api
                .send(
                    api.http
                        .get(kv_url(&base, &key, level.consistency.as_deref())),
                )
                .await?;
            match status {
                200 => {
                    let mut out = std::io::stdout().lock();
                    out.write_all(&body)?;
                    if out.is_terminal() && !body.ends_with(b"\n") {
                        out.write_all(b"\n")?;
                    }
                    Ok(Outcome::Ok)
                }
                404 => Ok(Outcome::NotFound(format!("not found: {key}"))),
                _ => Err(api.error(status, &body)),
            }
        }
        Command::Delete { key, level } => {
            let (status, body) = api
                .send(
                    api.http
                        .delete(kv_url(&base, &key, level.consistency.as_deref())),
                )
                .await?;
            if status >= 400 {
                return Err(api.error(status, &body));
            }
            eprintln!("ok: deleted {key}");
            Ok(Outcome::Ok)
        }
        Command::Scan {
            keys_only,
            limit,
            cursor,
            level,
        } => {
            let options = ScanOptions {
                keys_only,
                limit,
                consistency: level.consistency,
            };
            scan(&api, &options, cursor).await
        }
        Command::Cluster(cmd) => cluster(&api, cmd).await,
        Command::Health => {
            let (status, _) = api
                .send(api.http.get(format!("{base}/health/ready")))
                .await?;
            if status == 200 {
                println!("ready");
                Ok(Outcome::Ok)
            } else {
                println!("not ready");
                Err(anyhow!("node at {base} is not ready (HTTP {status})"))
            }
        }
        Command::Metrics => {
            let (status, body) = api.send(api.http.get(format!("{base}/metrics"))).await?;
            if status != 200 {
                return Err(api.error(status, &body));
            }
            std::io::stdout().lock().write_all(&body)?;
            Ok(Outcome::Ok)
        }
        Command::Bench(_) | Command::Certs(_) | Command::Token(_) | Command::Restore(_) => {
            unreachable!("handled above")
        }
    }
}

struct ScanOptions {
    keys_only: bool,
    limit: u32,
    consistency: Option<String>,
}

/// The cursor of the start of the ring, printed when the first page of a scan fails.
const SCAN_START: &str = "0000000000000000";

/// Requests pages until `next` is null, printing each page as it arrives, so memory does not
/// grow with the cluster. If a page fails, the lines printed so far are valid and the error
/// says which cursor to resume from.
async fn scan(api: &Api, options: &ScanOptions, cursor: Option<String>) -> anyhow::Result<Outcome> {
    let mut out = std::io::BufWriter::new(std::io::stdout());
    let mut cursor = cursor;
    loop {
        let page = match scan_page(api, options, cursor.as_deref()).await {
            Ok(page) => page,
            Err(e) => {
                out.flush()?;
                let resume = cursor.as_deref().unwrap_or(SCAN_START);
                return Err(anyhow!("{e:#}\nresume with --cursor {resume}"));
            }
        };
        for record in &page.records {
            if options.keys_only {
                match (&record.key, &record.key_base64) {
                    (Some(key), _) => writeln!(out, "{key}")?,
                    (None, Some(b64)) => writeln!(out, "base64:{b64}")?,
                    (None, None) => anyhow::bail!("the node returned a record without a key"),
                }
            } else {
                serde_json::to_writer(&mut out, record)?;
                out.write_all(b"\n")?;
            }
        }
        out.flush()?;
        match page.next {
            Some(next) => cursor = Some(next),
            None => return Ok(Outcome::Ok),
        }
    }
}

fn scan_url(base: &str, options: &ScanOptions, cursor: Option<&str>) -> String {
    let mut url = format!("{base}/v1/scan?limit={}", options.limit);
    if let Some(c) = cursor {
        url.push_str("&cursor=");
        url.push_str(&encode_key(c));
    }
    if let Some(c) = &options.consistency {
        url.push_str("&consistency=");
        url.push_str(&encode_key(c));
    }
    if options.keys_only {
        url.push_str("&values=false");
    }
    url
}

async fn scan_page(
    api: &Api,
    options: &ScanOptions,
    cursor: Option<&str>,
) -> anyhow::Result<ScanResponse> {
    let (status, body) = api
        .send(api.http.get(scan_url(&api.base, options, cursor)))
        .await?;
    if status != 200 {
        return Err(api.error(status, &body));
    }
    serde_json::from_slice(&body).context("the node's scan page is not valid JSON")
}

async fn cluster(api: &Api, cmd: ClusterCommand) -> anyhow::Result<Outcome> {
    match cmd {
        ClusterCommand::Status { json } => {
            let (status, body) = api
                .send(api.http.get(format!("{}/v1/cluster", api.base)))
                .await?;
            if status >= 400 {
                return Err(api.error(status, &body));
            }
            if json {
                println!("{}", String::from_utf8_lossy(&body));
            } else {
                print!("{}", format_status(&serde_json::from_slice(&body)?));
            }
        }
        ClusterCommand::Repair => {
            let r = api.admin("/v1/admin/repair").await?;
            println!(
                "repair finished: {} ranges compared, {} already in sync, {} records transferred, {} errors",
                r["ranges_compared"], r["ranges_in_sync"], r["records_transferred"], r["errors"]
            );
        }
        ClusterCommand::Cleanup => {
            let r = api.admin("/v1/admin/cleanup").await?;
            println!("cleanup finished: {} records removed", r["records_removed"]);
        }
        ClusterCommand::Decommission => {
            let r = api.admin("/v1/admin/decommission").await?;
            println!(
                "decommission {}: {}",
                r["status"].as_str().unwrap_or("?"),
                r["detail"].as_str().unwrap_or("")
            );
        }
        ClusterCommand::Snapshot(_) => unreachable!("handled in run"),
        ClusterCommand::Remove { node_id } => {
            let r = api.admin(&format!("/v1/admin/remove/{node_id}")).await?;
            println!(
                "remove {}: {}",
                r["status"].as_str().unwrap_or("?"),
                r["detail"].as_str().unwrap_or("")
            );
        }
    }
    Ok(Outcome::Ok)
}

/// Renders cluster status as an aligned table. The answering node is marked with `*`.
pub fn format_status(s: &ClusterStatus) -> String {
    let mut out = format!(
        "cluster {} | replication factor {} | {} vnodes per node | {} members\n\n",
        s.cluster_name,
        // The setting as given (a list of regions or a number); 0.2 nodes send only the number.
        if s.replication.is_empty() {
            s.replication_factor.to_string()
        } else {
            s.replication.clone()
        },
        s.vnodes,
        s.members.len()
    );
    let header = [
        "",
        "NODE ID",
        "ADDRESS",
        "PEER ADDRESS",
        "REGION",
        "ZONE",
        "STATUS",
        "OWNS",
        "GEN",
    ];
    let rows: Vec<[String; 9]> = s
        .members
        .iter()
        .map(|m| {
            [
                if m.node_id == s.node_id {
                    "*".into()
                } else {
                    " ".into()
                },
                m.node_id.chars().take(8).collect(),
                m.address.clone(),
                m.peer_address.clone(),
                if m.region.is_empty() {
                    "-".into()
                } else {
                    m.region.clone()
                },
                if m.zone.is_empty() {
                    "-".into()
                } else {
                    m.zone.clone()
                },
                m.status.clone(),
                format!("{:.1}%", m.ring_share),
                m.generation.to_string(),
            ]
        })
        .collect();
    let widths: Vec<usize> = (0..9)
        .map(|i| {
            rows.iter()
                .map(|r| r[i].len())
                .chain([header[i].len()])
                .max()
                .unwrap_or(0)
        })
        .collect();
    let line = |cells: &[String]| {
        cells
            .iter()
            .zip(&widths)
            .map(|(c, w)| format!("{c:<w$}"))
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_string()
            + "\n"
    };
    out.push_str(&line(&header.map(String::from)));
    for r in rows {
        out.push_str(&line(&r));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(base_url("127.0.0.1:7070"), "http://127.0.0.1:7070");
        assert_eq!(base_url("http://h:1/"), "http://h:1");
        assert_eq!(
            kv_url("http://h", "a/b c", Some("all")),
            "http://h/v1/kv/a%2Fb%20c?consistency=all"
        );
        assert_eq!(kv_url("http://h", "user:1", None), "http://h/v1/kv/user:1");
    }

    #[test]
    fn token_file_permission_rule() {
        for (mode, uid, open) in [
            (0o600, 1000, false),
            (0o400, 1000, false),
            (0o644, 1000, true),
            (0o640, 1000, true),
            (0o604, 1000, true),
            (0o440, 0, false),
            (0o640, 0, false),
            (0o660, 0, true),
            (0o644, 0, true),
        ] {
            assert_eq!(
                readable_by_others(mode, uid),
                open,
                "mode {mode:o} uid {uid}"
            );
        }
    }
}
