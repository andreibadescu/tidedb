//! `tidedb cluster snapshot` and `tidedb restore`: backups of a whole cluster.
//!
//! A backup is every node's snapshot (its SSTables at one moment, see the storage engine) copied
//! off the node, plus `backup.json`, which lists every file with its size and SHA-256 and is
//! written last: a backup without it is incomplete. Restoring merges the snapshots of all nodes
//! (replicas hold copies of the same keys, maybe in different versions; the newest wins), loads
//! the records with their timestamps into a cluster of any size, and reads every key back.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, anyhow, bail};
use clap::Args;
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use ring::digest;
use serde::{Deserialize, Serialize};
use tidedb_types::api::{
    ClusterStatus, LoadResponse, MemberStatus, SnapshotInfo, TIMESTAMP_HEADER, valid_snapshot_name,
};
use tidedb_types::{Consistency, Record};
use tokio::io::AsyncWriteExt;

use crate::s3;

const BACKUP_FILE: &str = "backup.json";
const FORMAT: u32 = 1;
/// A load request carries at most this many records, or about this many bytes.
const LOAD_RECORDS: usize = 1_000;
const LOAD_BYTES: usize = 4 * 1024 * 1024;
const LOADS_IN_FLIGHT: usize = 4;
const READS_IN_FLIGHT: usize = 32;

#[derive(Args, Clone)]
pub struct S3Args {
    /// S3-compatible endpoint for s3:// locations, as http(s)://host[:port] [default: AWS for
    /// AWS_REGION]. Credentials come from AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY and
    /// AWS_SESSION_TOKEN.
    #[arg(long, env = "TIDEDB_S3_ENDPOINT")]
    pub s3_endpoint: Option<String>,
}

#[derive(Args)]
pub struct SnapshotArgs {
    /// Where to copy the backup: a directory or s3://bucket/prefix. The backup goes to
    /// DEST/NAME.
    #[arg(long, value_name = "DEST")]
    pub to: String,
    /// Name of the backup and of the node snapshots [default: tidedb-<UTC time>].
    #[arg(long)]
    pub name: Option<String>,
    /// Keep the snapshots on the nodes after copying them (delete them with
    /// DELETE /v1/admin/snapshots/NAME).
    #[arg(long)]
    pub keep: bool,
    #[command(flatten)]
    pub s3: S3Args,
}

#[derive(Args)]
pub struct RestoreArgs {
    /// The backup: a directory or s3://bucket/prefix/NAME (the location holding backup.json).
    #[arg(long, value_name = "SRC")]
    pub from: String,
    /// Consistency level of the load: one, quorum, all or local_quorum.
    #[arg(long, short = 'c', default_value = "all")]
    pub consistency: String,
    /// Only compare the cluster with the backup; load nothing.
    #[arg(long, conflicts_with = "no_verify")]
    pub verify_only: bool,
    /// Only load; do not read every key back.
    #[arg(long)]
    pub no_verify: bool,
    /// Directory for the files downloaded from object storage, deleted afterwards; it needs
    /// as much free space as the backup [default: $TMPDIR or /tmp].
    #[arg(long, value_name = "DIR")]
    pub work_dir: Option<PathBuf>,
    #[command(flatten)]
    pub s3: S3Args,
}

/// `backup.json`.
#[derive(Debug, Serialize, Deserialize)]
pub struct Backup {
    pub format: u32,
    pub name: String,
    pub created_ms: u64,
    pub cluster: String,
    pub replication_factor: usize,
    pub tidedb_version: String,
    pub nodes: Vec<BackupNode>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BackupNode {
    pub node_id: String,
    pub address: String,
    pub files: Vec<BackupFile>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BackupFile {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

// Node IDs and file paths name directories and files on this machine: a restore reads
// `<backup>/<node-id>/<path>` or downloads into `<work-dir>/<node-id>/<path>`, and a snapshot
// to a directory writes `<dest>/<name>/<node-id>/<path>`. They come from `backup.json` or from
// the nodes, so they are checked before any file is touched: a `..`, a `/` too many or an
// absolute path would otherwise read or write files outside those directories.

/// Whether `id` is a node ID as nodes write it: a UUID in its lowercase hyphenated form
/// (`8-4-4-4-12` hexadecimal digits). Such a name is one plain directory name.
fn valid_node_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

/// Whether `path` is a file a node snapshot holds: `MANIFEST` or `sst/<digits>.sst` with at
/// least six digits (see the storage engine), and nothing else.
fn valid_snapshot_file(path: &str) -> bool {
    path == "MANIFEST"
        || path
            .strip_prefix("sst/")
            .and_then(|f| f.strip_suffix(".sst"))
            .is_some_and(|id| id.len() >= 6 && id.bytes().all(|b| b.is_ascii_digit()))
}

/// Checks a node ID and the paths of its snapshot files: one MANIFEST, SSTables, no duplicates.
fn check_node_files<'a>(
    node_id: &str,
    paths: impl IntoIterator<Item = &'a str>,
) -> anyhow::Result<()> {
    if !valid_node_id(node_id) {
        bail!(
            "invalid node ID {node_id:?}: expected a UUID such as 0b6d3f1e-8c2a-4f5e-9d71-2a4c6e8f0a1b"
        );
    }
    let mut seen = std::collections::HashSet::new();
    let mut manifest = false;
    for p in paths {
        if !valid_snapshot_file(p) {
            bail!(
                "invalid file {p:?} for node {node_id}: a snapshot holds only MANIFEST and sst/NNNNNN.sst"
            );
        }
        if !seen.insert(p) {
            bail!("file {p:?} is listed twice for node {node_id}");
        }
        manifest |= p == "MANIFEST";
    }
    if !manifest {
        bail!("node {node_id} has no MANIFEST");
    }
    Ok(())
}

/// Checks everything in `backup.json` that names a file, before any file is read or written.
fn check_backup(backup: &Backup) -> anyhow::Result<()> {
    let mut ids = std::collections::HashSet::new();
    for node in &backup.nodes {
        check_node_files(&node.node_id, node.files.iter().map(|f| f.path.as_str()))?;
        if !ids.insert(node.node_id.as_str()) {
            bail!("node {} is listed twice", node.node_id);
        }
    }
    Ok(())
}

/// `root.join(rel)`, after checking that it resolves (symbolic links included) to a file
/// inside `root`, so a link in a backup directory cannot make the restore read another file.
fn contained(root: &Path, rel: &str) -> anyhow::Result<PathBuf> {
    let path = root.join(rel);
    let real = path
        .canonicalize()
        .with_context(|| format!("cannot read {}", path.display()))?;
    let real_root = root
        .canonicalize()
        .with_context(|| format!("cannot read {}", root.display()))?;
    if !real.starts_with(&real_root) || !real.is_file() {
        bail!(
            "{} is not a file inside the backup directory {}; nothing was loaded",
            path.display(),
            root.display()
        );
    }
    Ok(path)
}

/// Talks to the nodes: the CLI's client with its token, but without a total timeout (files can
/// be large), and the scheme of `--node` for the members' addresses.
pub struct Nodes {
    pub http: reqwest::Client,
    pub base: String,
    pub has_token: bool,
}

impl Nodes {
    fn url_of(&self, address: &str) -> String {
        let scheme = if self.base.starts_with("https://") {
            "https"
        } else {
            "http"
        };
        format!("{scheme}://{address}")
    }

    async fn send(
        &self,
        req: reqwest::RequestBuilder,
        what: &str,
    ) -> anyhow::Result<reqwest::Response> {
        let resp = req
            .send()
            .await
            .map_err(|e| anyhow!("{what}: cannot reach the node: {}", crate::root_cause(&e)))?;
        if resp.status().is_success() {
            return Ok(resp);
        }
        let status = resp.status().as_u16();
        let body = resp.bytes().await.unwrap_or_default();
        let e = crate::api_error(status, &body).context(what.to_string());
        Err(if status == 401 && !self.has_token {
            e.context("this node requires a token: set TIDEDB_TOKEN or --token-file")
        } else {
            e
        })
    }

    async fn json<T: serde::de::DeserializeOwned>(
        &self,
        req: reqwest::RequestBuilder,
        what: &str,
    ) -> anyhow::Result<T> {
        let resp = self.send(req, what).await?;
        let body = resp.bytes().await.with_context(|| what.to_string())?;
        serde_json::from_slice(&body).with_context(|| format!("{what}: unexpected answer"))
    }
}

/// Where a backup lives.
pub enum Location {
    Dir(PathBuf),
    S3(Box<s3::Store>),
}

impl Location {
    /// A directory, or `s3://bucket/prefix` (needs credentials in the environment).
    pub fn parse(
        location: &str,
        s3args: &S3Args,
        ca_cert: Option<&Path>,
        timeout: Duration,
    ) -> anyhow::Result<Self> {
        if !location.starts_with("s3://") {
            return Ok(Location::Dir(PathBuf::from(location)));
        }
        let (bucket, prefix) = s3::parse_url(location).ok_or_else(|| {
            anyhow!("invalid object storage location {location:?}: expected s3://bucket/prefix")
        })?;
        let config = s3::Config::from_env(s3args.s3_endpoint.as_deref())?;
        // A client of its own: the TideDB token must never reach the store.
        let http = crate::build_client(
            crate::http_builder(&[config.endpoint.to_string()], ca_cert, None)?
                .connect_timeout(Duration::from_secs(10))
                .read_timeout(timeout.max(Duration::from_secs(30))),
        )?;
        Ok(Location::S3(Box::new(s3::Store::new(
            http, config, bucket, prefix,
        ))))
    }

    fn display(&self, key: &str) -> String {
        match self {
            Location::Dir(dir) => dir.join(key).display().to_string(),
            Location::S3(store) => store.display(key),
        }
    }

    async fn get_bytes(&self, key: &str) -> anyhow::Result<Option<Vec<u8>>> {
        match self {
            Location::Dir(dir) => match tokio::fs::read(dir.join(key)).await {
                Ok(data) => Ok(Some(data)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(anyhow!("cannot read {}: {e}", self.display(key))),
            },
            Location::S3(store) => match store.get(key).await? {
                Some(resp) => Ok(Some(
                    resp.bytes()
                        .await
                        .with_context(|| format!("downloading {}", store.display(key)))?
                        .to_vec(),
                )),
                None => Ok(None),
            },
        }
    }

    async fn put_bytes(&self, key: &str, data: Vec<u8>) -> anyhow::Result<()> {
        match self {
            Location::Dir(dir) => {
                // Written under a temporary name and renamed, so it appears complete or not at all.
                let path = dir.join(key);
                let tmp = path.with_extension("tmp");
                tokio::fs::write(&tmp, data)
                    .await
                    .with_context(|| format!("cannot write {}", tmp.display()))?;
                tokio::fs::rename(&tmp, &path)
                    .await
                    .with_context(|| format!("cannot write {}", path.display()))
            }
            Location::S3(store) => store.put_bytes(key, data).await,
        }
    }

    /// Copies a response body to `key`, returning its size and SHA-256.
    async fn put_response(
        &self,
        key: &str,
        resp: reqwest::Response,
        len: u64,
    ) -> anyhow::Result<(u64, String)> {
        match self {
            Location::Dir(dir) => {
                let path = dir.join(key);
                if let Some(parent) = path.parent() {
                    tokio::fs::create_dir_all(parent)
                        .await
                        .with_context(|| format!("cannot create {}", parent.display()))?;
                }
                // A new file only: never one (or a link) that is already there.
                let mut file = tokio::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                    .await
                    .with_context(|| format!("cannot create {}", path.display()))?;
                let mut hash = digest::Context::new(&digest::SHA256);
                let mut bytes = 0u64;
                let mut resp = resp;
                while let Some(chunk) = resp
                    .chunk()
                    .await
                    .with_context(|| format!("downloading for {}", path.display()))?
                {
                    hash.update(&chunk);
                    bytes += chunk.len() as u64;
                    file.write_all(&chunk)
                        .await
                        .with_context(|| format!("cannot write {}", path.display()))?;
                }
                file.sync_all().await?;
                Ok((bytes, s3::hex(hash.finish().as_ref())))
            }
            Location::S3(store) => {
                let state = Arc::new(Mutex::new((digest::Context::new(&digest::SHA256), 0u64)));
                let seen = state.clone();
                let stream = resp.bytes_stream().map(move |chunk| {
                    if let Ok(c) = &chunk {
                        let mut s = seen.lock().unwrap();
                        s.0.update(c);
                        s.1 += c.len() as u64;
                    }
                    chunk
                });
                store
                    .put_stream(key, len, reqwest::Body::wrap_stream(stream))
                    .await?;
                let (hash, bytes) = Arc::try_unwrap(state)
                    .map_err(|_| anyhow!("upload of {} still running", store.display(key)))?
                    .into_inner()
                    .unwrap();
                Ok((bytes, s3::hex(hash.finish().as_ref())))
            }
        }
    }
}

fn default_name() -> String {
    format!("tidedb-{}", s3::amz_date(SystemTime::now()))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// `tidedb cluster snapshot`.
pub async fn snapshot(nodes: &Nodes, dest: Location, args: SnapshotArgs) -> anyhow::Result<()> {
    let name = args.name.clone().unwrap_or_else(default_name);
    if !valid_snapshot_name(&name) {
        bail!(
            "invalid backup name {name:?}: use 1 to 64 characters from A-Z a-z 0-9 . _ - and do not start with a dot"
        );
    }
    let status: ClusterStatus = nodes
        .json(
            nodes.http.get(format!("{}/v1/cluster", nodes.base)),
            "reading the cluster status",
        )
        .await?;
    let members: Vec<&MemberStatus> = status
        .members
        .iter()
        .filter(|m| m.status != "left")
        .collect();
    let not_up: Vec<String> = members
        .iter()
        .filter(|m| m.status != "up")
        .map(|m| format!("{} ({}) is {}", m.node_id, m.address, m.status))
        .collect();
    if !not_up.is_empty() {
        bail!(
            "every member must be up for a backup, so that it holds every acknowledged write: {}",
            not_up.join(", ")
        );
    }
    // The CLI reaches every member at the client address it advertises.
    for m in &members {
        if !valid_node_id(&m.node_id) {
            bail!(
                "the cluster lists the invalid node ID {:?} at {}: expected a UUID",
                m.node_id,
                m.address
            );
        }
        let host = m
            .address
            .rsplit_once(':')
            .map_or(m.address.as_str(), |(h, _)| h);
        if matches!(host, "0.0.0.0" | "[::]" | "::" | "") {
            bail!(
                "node {} advertises the client address {}, which other machines cannot reach; start it with --advertise-client",
                m.node_id,
                m.address
            );
        }
    }
    // Claim the name at the destination before touching the nodes.
    match &dest {
        Location::Dir(dir) => {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("cannot create {}", dir.display()))?;
            std::fs::create_dir(dir.join(&name)).map_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    anyhow!(
                        "{} already exists; choose another --name",
                        dir.join(&name).display()
                    )
                } else {
                    anyhow!("cannot create {}: {e}", dir.join(&name).display())
                }
            })?;
        }
        Location::S3(_) => {
            if dest
                .get_bytes(&format!("{name}/{BACKUP_FILE}"))
                .await?
                .is_some()
            {
                bail!(
                    "{} already exists; choose another --name",
                    dest.display(&name)
                );
            }
        }
    }

    // Snapshot every node at about the same moment.
    let results = futures::future::join_all(members.iter().map(|m| {
        let req = nodes
            .http
            .post(format!("{}/v1/admin/snapshots", nodes.url_of(&m.address)))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(serde_json::json!({ "name": name }).to_string());
        let what = format!("snapshot on node {} ({})", m.node_id, m.address);
        async move { nodes.json::<SnapshotInfo>(req, &what).await }
    }))
    .await;
    let mut taken = Vec::new();
    let mut failure = None;
    for (r, m) in results.into_iter().zip(&members) {
        match r {
            // A node that answers for another address (two members advertising the same
            // client address) would make the backup miss a node.
            Ok(info) if info.node_id != m.node_id => {
                failure = Some(anyhow!(
                    "{} answered as node {}, but the cluster lists node {} there; check each node's --advertise-client",
                    m.address,
                    info.node_id,
                    m.node_id
                ));
                taken.push(info);
            }
            Ok(info) => taken.push(info),
            Err(e) => failure = Some(e),
        }
    }
    let result = match failure {
        Some(e) => Err(e),
        None => copy_backup(nodes, &dest, &name, &status, &members, &taken).await,
    };
    if !args.keep {
        for m in taken
            .iter()
            .filter_map(|i| members.iter().find(|m| m.node_id == i.node_id))
        {
            let url = format!("{}/v1/admin/snapshots/{name}", nodes.url_of(&m.address));
            if let Err(e) = nodes
                .send(nodes.http.delete(url), "deleting the node snapshot")
                .await
            {
                eprintln!(
                    "warning: snapshot {name} stays on node {}: {e:#}",
                    m.node_id
                );
            }
        }
    }
    let backup = result.map_err(|e| {
        e.context(format!(
            "the backup at {} is incomplete (it has no {BACKUP_FILE})",
            dest.display(&name)
        ))
    })?;
    let files: usize = backup.nodes.iter().map(|n| n.files.len()).sum();
    let bytes: u64 = backup
        .nodes
        .iter()
        .flat_map(|n| &n.files)
        .map(|f| f.bytes)
        .sum();
    println!(
        "backup {name}: {} nodes, {files} files, {bytes} bytes, at {}",
        backup.nodes.len(),
        dest.display(&name)
    );
    Ok(())
}

async fn copy_backup(
    nodes: &Nodes,
    dest: &Location,
    name: &str,
    status: &ClusterStatus,
    members: &[&MemberStatus],
    taken: &[SnapshotInfo],
) -> anyhow::Result<Backup> {
    let mut backup = Backup {
        format: FORMAT,
        name: name.to_string(),
        created_ms: now_ms(),
        cluster: status.cluster_name.clone(),
        replication_factor: status.replication_factor,
        tidedb_version: env!("CARGO_PKG_VERSION").to_string(),
        nodes: Vec::new(),
    };
    for m in members {
        let info = taken
            .iter()
            .find(|i| i.node_id == m.node_id)
            .ok_or_else(|| anyhow!("node {} took no snapshot", m.node_id))?;
        let mut node = BackupNode {
            node_id: m.node_id.clone(),
            address: m.address.clone(),
            files: Vec::new(),
        };
        check_node_files(&m.node_id, info.files.iter().map(|f| f.path.as_str()))
            .context("the node's snapshot listing")?;
        for f in &info.files {
            if f.bytes > s3::MAX_PUT_BYTES && matches!(dest, Location::S3(_)) {
                bail!(
                    "{} on node {} is {} bytes; one upload to object storage is at most {} bytes",
                    f.path,
                    m.node_id,
                    f.bytes,
                    s3::MAX_PUT_BYTES
                );
            }
        }
        for f in &info.files {
            let url = format!(
                "{}/v1/admin/snapshots/{name}/{}",
                nodes.url_of(&m.address),
                f.path
            );
            let what = format!("downloading {} from node {}", f.path, m.node_id);
            let resp = nodes.send(nodes.http.get(url), &what).await?;
            let key = format!("{name}/{}/{}", m.node_id, f.path);
            let (bytes, sha256) = dest.put_response(&key, resp, f.bytes).await?;
            if bytes != f.bytes {
                bail!("{what}: got {bytes} bytes, expected {}", f.bytes);
            }
            node.files.push(BackupFile {
                path: f.path.clone(),
                bytes,
                sha256,
            });
        }
        eprintln!("copied node {} ({} files)", m.node_id, node.files.len());
        backup.nodes.push(node);
    }
    let json = serde_json::to_vec_pretty(&backup).expect("backup serializes");
    dest.put_bytes(&format!("{name}/{BACKUP_FILE}"), json)
        .await?;
    Ok(backup)
}

/// Deletes a directory when dropped.
struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// SHA-256 of a file, read in chunks.
fn file_sha256(path: &Path) -> std::io::Result<(u64, String)> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut buf = vec![0u8; 256 * 1024];
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, s3::hex(hash.finish().as_ref())))
}

/// What a restore did.
#[derive(Default, Debug)]
struct Counts {
    records: u64,
    deleted: u64,
}

/// `tidedb restore`.
pub async fn restore(nodes: &Nodes, src: Location, args: RestoreArgs) -> anyhow::Result<()> {
    let cl: Consistency = args
        .consistency
        .parse()
        .map_err(|e: tidedb_types::ParseConsistencyError| anyhow!("{e}"))?;
    let data = src.get_bytes(BACKUP_FILE).await?.ok_or_else(|| {
        anyhow!(
            "{} not found: not a backup, or an incomplete one",
            src.display(BACKUP_FILE)
        )
    })?;
    let backup: Backup = serde_json::from_slice(&data)
        .with_context(|| format!("{} does not parse", src.display(BACKUP_FILE)))?;
    if backup.format != FORMAT {
        bail!(
            "backup format {} is not supported (expected {FORMAT})",
            backup.format
        );
    }

    // Every name in backup.json that becomes a path is checked before any file is touched.
    check_backup(&backup).with_context(|| {
        format!(
            "{} is not a valid backup; nothing was read or loaded",
            src.display(BACKUP_FILE)
        )
    })?;

    // Fetch (from object storage) and check every file before loading anything. The work
    // directory is new (creating it fails if the name exists), so nothing in it was placed
    // there by anyone else, and only then is it deleted afterwards.
    let work = match &src {
        Location::S3(_) => {
            let parent = args.work_dir.clone().unwrap_or_else(std::env::temp_dir);
            let dir = parent.join(format!(
                "tidedb-restore-{}-{}",
                std::process::id(),
                now_ms()
            ));
            std::fs::create_dir_all(&parent)
                .and_then(|()| std::fs::create_dir(&dir))
                .with_context(|| {
                    format!(
                        "cannot create the work directory {}; choose a writable one with --work-dir",
                        dir.display()
                    )
                })?;
            Some(TempDir(dir))
        }
        Location::Dir(_) => None,
    };
    let root = match (&src, &work) {
        (Location::Dir(d), _) => d.clone(),
        (Location::S3(_), Some(w)) => w.0.clone(),
        (Location::S3(_), None) => {
            unreachable!("a restore from object storage has a work directory")
        }
    };
    let mut dirs = Vec::new();
    for node in &backup.nodes {
        let dir = root.join(&node.node_id);
        for f in &node.files {
            let key = format!("{}/{}", node.node_id, f.path);
            let path = match &src {
                Location::S3(store) => {
                    let resp = store
                        .get(&key)
                        .await?
                        .ok_or_else(|| anyhow!("{} is missing", store.display(&key)))?;
                    Location::Dir(root.clone())
                        .put_response(&key, resp, f.bytes)
                        .await?;
                    root.join(&key)
                }
                Location::Dir(_) => contained(&root, &key)?,
            };
            let p = path.clone();
            let (bytes, sha256) = tokio::task::spawn_blocking(move || file_sha256(&p))
                .await?
                .with_context(|| format!("cannot read {}", src.display(&key)))?;
            if bytes != f.bytes || sha256 != f.sha256 {
                bail!(
                    "{} does not match the backup: {bytes} bytes with SHA-256 {sha256}, expected {} bytes with SHA-256 {}; nothing was loaded",
                    src.display(&key),
                    f.bytes,
                    f.sha256
                );
            }
        }
        // Loading reads the SSTables the MANIFEST names: each must be a file checked above.
        let d = dir.clone();
        let tables = tokio::task::spawn_blocking(move || tidedb_storage::snapshot::table_files(&d))
            .await?
            .with_context(|| format!("cannot open the snapshot of node {}", node.node_id))?;
        if let Some(t) = tables
            .iter()
            .find(|t| !node.files.iter().any(|f| &f.path == *t))
        {
            bail!(
                "the MANIFEST of node {} names {t}, which {BACKUP_FILE} does not list; nothing was loaded",
                node.node_id
            );
        }
        dirs.push(dir);
    }
    eprintln!(
        "backup {} of cluster {}: {} nodes, every file checked",
        backup.name,
        backup.cluster,
        backup.nodes.len()
    );
    if !args.verify_only {
        let counts = load(nodes, &dirs, cl).await?;
        println!(
            "loaded {} records ({} of them deletes) at {}",
            counts.records, counts.deleted, args.consistency
        );
    }
    if !args.no_verify {
        let (checked, differ) = verify(nodes, &dirs).await?;
        if !differ.is_empty() {
            let shown: Vec<&str> = differ.iter().take(10).map(String::as_str).collect();
            bail!(
                "{} of {checked} keys differ from the backup: {}",
                differ.len(),
                shown.join("; ")
            );
        }
        println!("verified {checked} keys: every key matches the backup");
    }
    Ok(())
}

/// Reads the merged records of all node snapshots on a blocking thread, in batches.
fn merged_batches(
    dirs: &[PathBuf],
    max_records: usize,
    max_bytes: usize,
) -> tokio::sync::mpsc::Receiver<anyhow::Result<Vec<Record>>> {
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    let dirs = dirs.to_vec();
    tokio::task::spawn_blocking(move || {
        let run = || -> anyhow::Result<()> {
            let mut tables = Vec::new();
            for d in &dirs {
                tables.extend(
                    tidedb_storage::snapshot::open_tables(d)
                        .with_context(|| format!("cannot open the snapshot in {}", d.display()))?,
                );
            }
            let mut batch = Vec::new();
            let mut bytes = 0usize;
            for r in tidedb_storage::snapshot::merge_newest(&tables) {
                let r = r?;
                let size = r.key.len() + r.value.as_ref().map_or(0, Vec::len) + 32;
                if !batch.is_empty() && (batch.len() >= max_records || bytes + size > max_bytes) {
                    if tx.blocking_send(Ok(std::mem::take(&mut batch))).is_err() {
                        return Ok(());
                    }
                    bytes = 0;
                }
                bytes += size;
                batch.push(r);
            }
            if !batch.is_empty() {
                let _ = tx.blocking_send(Ok(batch));
            }
            Ok(())
        };
        if let Err(e) = run() {
            let _ = tx.blocking_send(Err(e));
        }
    });
    rx
}

async fn load(nodes: &Nodes, dirs: &[PathBuf], cl: Consistency) -> anyhow::Result<Counts> {
    let mut batches = merged_batches(dirs, LOAD_RECORDS, LOAD_BYTES);
    let url = format!("{}/v1/admin/load?consistency={cl}", nodes.base);
    let mut counts = Counts::default();
    let mut in_flight = FuturesUnordered::new();
    while let Some(batch) = batches.recv().await {
        let batch = batch?;
        counts.records += batch.len() as u64;
        counts.deleted += batch.iter().filter(|r| r.is_tombstone()).count() as u64;
        let body = postcard::to_allocvec(&batch).expect("records encode");
        let req = nodes
            .http
            .post(&url)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(body);
        let expected = batch.len();
        in_flight.push(async move {
            let r = nodes.json::<LoadResponse>(req, "loading records").await?;
            if r.records != expected {
                bail!("the node stored {} of {expected} records", r.records);
            }
            Ok(())
        });
        while in_flight.len() >= LOADS_IN_FLIGHT {
            in_flight.next().await.expect("a load in flight")?;
        }
    }
    while let Some(done) = in_flight.next().await {
        done?;
    }
    Ok(counts)
}

/// Reads every key of the backup back through the client API; returns how many keys were
/// checked and a description of each difference.
async fn verify(nodes: &Nodes, dirs: &[PathBuf]) -> anyhow::Result<(u64, Vec<String>)> {
    let mut batches = merged_batches(dirs, READS_IN_FLIGHT, usize::MAX);
    let mut checked = 0u64;
    let mut differ = Vec::new();
    while let Some(batch) = batches.recv().await {
        let batch = batch?;
        checked += batch.len() as u64;
        let results = futures::future::join_all(batch.into_iter().map(|r| async move {
            let got = match String::from_utf8(r.key.clone()) {
                Ok(key) => Some(
                    nodes
                        .http
                        .get(crate::kv_url(&nodes.base, &key, Some("quorum")))
                        .send()
                        .await,
                ),
                Err(_) => None,
            };
            compare(r, got).await
        }))
        .await;
        for r in results {
            if let Some(d) = r? {
                differ.push(d);
            }
        }
    }
    Ok((checked, differ))
}

/// `None` if the cluster returns what the backup holds for this key, otherwise why not.
async fn compare(
    want: Record,
    got: Option<reqwest::Result<reqwest::Response>>,
) -> anyhow::Result<Option<String>> {
    let key = String::from_utf8_lossy(&want.key).into_owned();
    let Some(got) = got else {
        return Ok(Some(format!(
            "{key:?}: not UTF-8, cannot be read through the client API"
        )));
    };
    let resp = got.map_err(|e| anyhow!("reading {key:?}: {}", crate::root_cause(&e)))?;
    let status = resp.status().as_u16();
    let ts = resp
        .headers()
        .get(TIMESTAMP_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let body = resp
        .bytes()
        .await
        .with_context(|| format!("reading {key:?}"))?;
    Ok(match (&want.value, status) {
        (None, 404) => None,
        (None, 200) => Some(format!(
            "{key:?}: deleted in the backup, but the cluster has a value"
        )),
        (Some(v), 200)
            if body.as_ref() == v.as_slice() && ts.as_deref() == Some(&want.ts.to_string()) =>
        {
            None
        }
        (Some(_), 200) => Some(format!(
            "{key:?}: the cluster has another value or timestamp ({} instead of {})",
            ts.unwrap_or_default(),
            want.ts
        )),
        (Some(_), 404) => Some(format!("{key:?}: missing in the cluster")),
        (_, s) => return Err(crate::api_error(s, &body).context(format!("reading {key:?}"))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0b6d3f1e-8c2a-4f5e-9d71-2a4c6e8f0a1b";

    fn backup(nodes: &[(&str, &[&str])]) -> Backup {
        Backup {
            format: FORMAT,
            name: "b1".into(),
            created_ms: 0,
            cluster: "tidedb".into(),
            replication_factor: 3,
            tidedb_version: "test".into(),
            nodes: nodes
                .iter()
                .map(|(id, files)| BackupNode {
                    node_id: id.to_string(),
                    address: "127.0.0.1:7070".into(),
                    files: files
                        .iter()
                        .map(|p| BackupFile {
                            path: p.to_string(),
                            bytes: 0,
                            sha256: String::new(),
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    #[test]
    fn backup_names_are_checked() {
        let ok = ["MANIFEST", "sst/000001.sst", "sst/1234567.sst"];
        assert!(check_backup(&backup(&[(ID, &ok)])).is_ok());
        let other = "ffffffff-0000-4000-8000-000000000000";
        assert!(check_backup(&backup(&[(ID, &ok), (other, &["MANIFEST"])])).is_ok());

        for id in [
            "",
            ".",
            "..",
            "../../victim",
            "/tmp/victim",
            "/",
            "a/b",
            "0b6d3f1e-8c2a-4f5e-9d71-2a4c6e8f0a1b/..",
            "../d3f1e-8c2a-4f5e-9d71-2a4c6e8f0a1b",
            "0B6D3F1E-8C2A-4F5E-9D71-2A4C6E8F0A1B",
            "0b6d3f1e8c2a4f5e9d712a4c6e8f0a1b",
            "0b6d3f1e-8c2a-4f5e-9d71-2a4c6e8f0a1",
            "0b6d3f1e-8c2a-4f5e-9d71-2a4c6e8f0a1bb",
            "0b6d3f1e-8c2a-4f5e-9d71-2a4c6e8f0a1g",
            "0b6d3f1e-8c2a-4f5e-9d71/2a4c6e8f0a1b",
            "0b6d3f1e-8c2a-4f5e-9d71\\2a4c6e8f0a1b",
            "0b6d3f1e-8c2a-4f5e-9d71-2a4c6e8f0a1\0",
            "C:\\victim",
            "node-1",
        ] {
            let err = check_backup(&backup(&[(id, &ok)])).unwrap_err();
            assert!(err.to_string().contains("invalid node ID"), "{id:?}: {err}");
        }

        for path in [
            "",
            ".",
            "..",
            "/etc/passwd",
            "../MANIFEST",
            "../../victim",
            "./MANIFEST",
            "MANIFEST/",
            "MANIFEST/..",
            "manifest",
            "sst",
            "sst/",
            "sst/../MANIFEST",
            "sst/..",
            "sst//000001.sst",
            "sst/./000001.sst",
            "sst/sub/000001.sst",
            "sst/000001.sst/",
            "sst/000001.sst/..",
            "sst\\000001.sst",
            "/sst/000001.sst",
            "sst/1.sst",
            "sst/00001.sst",
            "sst/abcdef.sst",
            "sst/000001.sst.tmp",
            "sst/-00001.sst",
            "sst/000001.log",
            "wal/000001.log",
            "snapshot.json",
            "node.json",
        ] {
            let err = check_backup(&backup(&[(ID, &["MANIFEST", path])])).unwrap_err();
            assert!(err.to_string().contains("invalid file"), "{path:?}: {err}");
        }

        let twice = check_backup(&backup(&[(ID, &ok), (ID, &ok)])).unwrap_err();
        assert!(twice.to_string().contains("listed twice"), "{twice}");
        let dup = check_backup(&backup(&[(ID, &["MANIFEST", "MANIFEST"])])).unwrap_err();
        assert!(dup.to_string().contains("listed twice"), "{dup}");
        let none = check_backup(&backup(&[(ID, &["sst/000001.sst"])])).unwrap_err();
        assert!(none.to_string().contains("no MANIFEST"), "{none}");
    }

    #[test]
    fn restore_reads_only_inside_the_backup() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("backup");
        std::fs::create_dir_all(root.join(ID).join("sst")).unwrap();
        std::fs::write(root.join(ID).join("MANIFEST"), b"m").unwrap();
        let outside = tmp.path().join("secret");
        std::fs::write(&outside, b"secret").unwrap();
        assert!(contained(&root, &format!("{ID}/MANIFEST")).is_ok());
        // A link to a file outside the backup, from a file and from a directory.
        symlink(&outside, root.join(ID).join("sst/000001.sst")).unwrap();
        let err = contained(&root, &format!("{ID}/sst/000001.sst")).unwrap_err();
        assert!(err.to_string().contains("not a file inside"), "{err}");
        let other = "ffffffff-0000-4000-8000-000000000000";
        symlink(tmp.path(), root.join(other)).unwrap();
        let err = contained(&root, &format!("{other}/secret")).unwrap_err();
        assert!(err.to_string().contains("not a file inside"), "{err}");
        // A directory is not a file.
        let err = contained(&root, &format!("{ID}/sst")).unwrap_err();
        assert!(err.to_string().contains("not a file inside"), "{err}");
    }
}
