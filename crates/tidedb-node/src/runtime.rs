//! Node lifecycle: start, readiness, graceful shutdown and (for tests) simulated crashes.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::Context;
use tidedb_storage::{Engine, EngineOptions, StorageError, SyncMode};
use tidedb_types::{Clock, Hlc, SystemClock};
use tokio::net::{TcpListener, TcpSocket};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;
use uuid::Uuid;

use crate::auth::{Auth, TokenFile};
use crate::config::{Config, TlsMode, WalSync};
use crate::identity::Identity;
use crate::metrics::Metrics;
use crate::node::{Node, NodeParts};
use crate::tls::NodeTls;
use crate::transport::Transport;
use crate::{api, http, logging, peer_api};

/// State shared between the HTTP servers and the node, which only exists once storage has
/// recovered.
pub struct Shared {
    node: OnceLock<Arc<Node>>,
    pub metrics: Arc<Metrics>,
    pub node_id: String,
    pub cluster: String,
    ready: AtomicBool,
    stopping: AtomicBool,
    decommissioned: AtomicBool,
    /// Cancelled when the node wants its process to exit (after a decommission).
    pub exit: CancellationToken,
    /// Authentication of client requests (`--auth-tokens`), if on.
    pub auth: Option<Arc<Auth>>,
}

impl Shared {
    pub fn node(&self) -> Option<Arc<Node>> {
        self.node.get().cloned()
    }
    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst) && !self.is_stopping()
    }
    pub fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }
    /// True if this node was decommissioned and is idling until it is removed.
    pub fn is_decommissioned(&self) -> bool {
        self.decommissioned.load(Ordering::SeqCst)
    }
    pub fn set_ready(&self, ready: bool) {
        self.ready.store(ready, Ordering::SeqCst);
    }
}

/// Hooks for tests and embedding.
#[derive(Default)]
pub struct StartOptions {
    /// Startup waits for this signal before opening storage (lets tests observe "not ready").
    pub before_recovery: Option<oneshot::Receiver<()>>,
    /// Wall clock for the HLC and tombstone ageing.
    pub clock: Option<Arc<dyn Clock>>,
    /// Peer client to use (tests pre-configure simulated partitions on it) [default: one
    /// built from the TLS settings].
    pub transport: Option<Arc<Transport>>,
    /// Bound sockets to listen on instead of binding `listen` and `peer_listen`. A test
    /// reserves an address with a bound socket that does not listen yet: connections to it
    /// are refused, and no other test can take the port before the node starts.
    pub client_socket: Option<TcpSocket>,
    pub peer_socket: Option<TcpSocket>,
}

/// A configuration with its identity, TLS files and token file loaded: enough to set up
/// logging before starting.
pub struct Prepared {
    pub config: Config,
    pub identity: Identity,
    pub previous_last_seen_ms: Option<u64>,
    pub tls: NodeTls,
    pub tokens: Option<TokenFile>,
}

/// Validates the configuration, reads the TLS files and the token file, and loads (or creates)
/// the node identity.
pub fn prepare(config: Config) -> anyhow::Result<Prepared> {
    config.validate().map_err(anyhow::Error::msg)?;
    let tls = NodeTls::load(&config)?;
    let tokens = config
        .auth_tokens
        .as_deref()
        .map(TokenFile::load)
        .transpose()?;
    let loaded = Identity::load_or_create(
        &config.data_dir,
        &config.cluster_name,
        &config.zone,
        &config.region,
        SystemClock.now_ms(),
        !config.unsafe_no_fsync,
    )?;
    Ok(Prepared {
        config,
        identity: loaded.identity,
        previous_last_seen_ms: loaded.previous_last_seen_ms,
        tls,
        tokens,
    })
}

pub struct RunningNode {
    pub node_id: Uuid,
    /// Bound client API address.
    pub client_addr: SocketAddr,
    /// Bound peer API address.
    pub peer_addr: SocketAddr,
    /// Advertised peer address (what other nodes and seed lists use).
    pub advertise: String,
    shared: Arc<Shared>,
    servers_stop: CancellationToken,
    servers: Vec<JoinHandle<()>>,
    startup: Option<JoinHandle<anyhow::Result<()>>>,
    span: tracing::Span,
}

impl RunningNode {
    /// Validates the config, loads the identity and starts the node.
    pub async fn start(config: Config, opts: StartOptions) -> anyhow::Result<Self> {
        Self::start_prepared(prepare(config)?, opts).await
    }

    /// Binds the listeners, starts serving, and starts recovery and joining in the background.
    /// Use [`RunningNode::wait_started`] to wait until the node is ready (or failed).
    pub async fn start_prepared(
        prepared: Prepared,
        mut opts: StartOptions,
    ) -> anyhow::Result<Self> {
        let Prepared {
            config,
            identity,
            previous_last_seen_ms,
            tls,
            tokens,
        } = prepared;
        if opts.transport.is_none() {
            opts.transport = Some(Arc::new(Transport::with_tls(tls.peer_client.clone())));
        }
        let span = tracing::info_span!("node", id = logging::short(&identity.node_id.to_string()));
        let client_listener = listen(opts.client_socket.take(), &config.listen).await?;
        let peer_listener = listen(opts.peer_socket.take(), &config.peer_listen).await?;
        let client_addr = client_listener.local_addr()?;
        let peer_addr = peer_listener.local_addr()?;
        let advertise = match &config.advertise {
            Some(a) => a.clone(),
            None if peer_addr.ip().is_unspecified() => anyhow::bail!(
                "--peer-listen {} is a wildcard address; set --advertise to the address other nodes should use",
                config.peer_listen
            ),
            None => peer_addr.to_string(),
        };
        let advertise_client = config
            .advertise_client
            .clone()
            .unwrap_or_else(|| client_addr.to_string());

        let metrics = Arc::new(Metrics::new());
        let auth = tokens.map(|file| Arc::new(Auth::new(file, metrics.clone())));
        let shared = Arc::new(Shared {
            node: OnceLock::new(),
            metrics,
            node_id: identity.node_id.to_string(),
            cluster: config.cluster_name.clone(),
            ready: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            decommissioned: AtomicBool::new(false),
            exit: CancellationToken::new(),
            auth: auth.clone(),
        });
        let tls_server = |acceptor: Option<tokio_rustls::TlsAcceptor>, api: &'static str| {
            acceptor.map(|acceptor| {
                shared.metrics.tls_handshake_failures.touch(&[api]);
                http::TlsServer {
                    acceptor,
                    api,
                    metrics: shared.metrics.clone(),
                }
            })
        };
        let servers_stop = CancellationToken::new();
        let mut servers = vec![
            http::serve(
                client_listener,
                api::router(shared.clone()),
                tls_server(tls.client_api, "client"),
                servers_stop.clone(),
                config.drain_timeout(),
                span.clone(),
            ),
            http::serve(
                peer_listener,
                peer_api::router(shared.clone()),
                tls_server(tls.peer_api, "peer"),
                servers_stop.clone(),
                config.drain_timeout(),
                span.clone(),
            ),
        ];
        span.in_scope(|| {
            tracing::info!(
                client = %client_addr,
                peer = %peer_addr,
                advertise = %advertise,
                cluster = %config.cluster_name,
                tls = ?config.tls,
                auth = auth.is_some(),
                generation = identity.generation,
                "TideDB node starting"
            );
            if auth.is_some() {
                warn_unprotected(config.tls);
            }
        });
        if let Some(auth) = auth {
            servers.push(tokio::spawn(
                auth.watch(servers_stop.clone()).instrument(span.clone()),
            ));
        }

        let node_id = identity.node_id;
        let startup = tokio::spawn(
            startup(
                shared.clone(),
                config,
                identity,
                previous_last_seen_ms,
                advertise_client,
                advertise.clone(),
                opts,
            )
            .instrument(span.clone()),
        );
        Ok(Self {
            node_id,
            client_addr,
            peer_addr,
            advertise,
            shared,
            servers_stop,
            servers,
            startup: Some(startup),
            span,
        })
    }

    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// The node, once storage has recovered.
    pub fn node(&self) -> Option<Arc<Node>> {
        self.shared.node()
    }

    pub fn is_ready(&self) -> bool {
        self.shared.is_ready()
    }

    /// Waits for startup (recovery, joining) to finish. Returns its error if it failed.
    pub async fn wait_started(&mut self) -> anyhow::Result<()> {
        match self.startup.as_mut() {
            Some(handle) => {
                let result = handle
                    .await
                    .map_err(|e| anyhow::anyhow!("startup task failed: {e}"))?;
                self.startup = None;
                result
            }
            None => Ok(()),
        }
    }

    /// Resolves when the node asks for its process to exit (after leaving the cluster).
    pub async fn exit_requested(&self) {
        self.shared.exit.cancelled().await
    }

    /// Graceful shutdown: become not ready, stop accepting requests, finish in-flight ones
    /// (up to the drain timeout), stop background work and flush storage.
    pub async fn shutdown(mut self) -> anyhow::Result<()> {
        let _enter = self.span.clone();
        async move {
            tracing::info!("shutting down");
            self.shared.set_ready(false);
            self.shared.stopping.store(true, Ordering::SeqCst);
            if let Some(startup) = self.startup.take() {
                startup.abort();
                let _ = startup.await;
            }
            self.servers_stop.cancel();
            for server in self.servers.drain(..) {
                let _ = server.await;
            }
            if let Some(node) = self.shared.node() {
                node.stop().await;
            }
            tracing::info!("shutdown complete");
            Ok(())
        }
        .instrument(_enter)
        .await
    }

    /// Simulates a crash (`kill -9`): drops every task and connection without flushing.
    pub async fn crash(mut self) {
        if let Some(startup) = self.startup.take() {
            startup.abort();
            let _ = startup.await;
        }
        for server in self.servers.drain(..) {
            server.abort();
            let _ = server.await;
        }
        if let Some(node) = self.shared.node() {
            node.abort();
        }
    }
}

/// Says what authentication does not protect when TLS does not cover both APIs.
/// Listens on `socket` if a test passed one, otherwise binds `addr`.
async fn listen(socket: Option<TcpSocket>, addr: &str) -> anyhow::Result<TcpListener> {
    match socket {
        Some(socket) => socket
            .listen(1024)
            .context("cannot listen on the given socket"),
        None => TcpListener::bind(addr)
            .await
            .with_context(|| format!("cannot listen on {addr}")),
    }
}

fn warn_unprotected(tls: TlsMode) {
    if !tls.client() {
        tracing::warn!(
            "--auth-tokens without client TLS (--tls client or all): tokens travel in plain text \
             and anyone on the network path can copy them"
        );
    }
    if !tls.peer() {
        tracing::warn!(
            "--auth-tokens without peer TLS (--tls peer or all): the peer API is not \
             authenticated, so anything that reaches the peer port can read and write replicas"
        );
    }
}

async fn startup(
    shared: Arc<Shared>,
    config: Config,
    identity: Identity,
    previous_last_seen_ms: Option<u64>,
    client_addr: String,
    peer_addr: String,
    opts: StartOptions,
) -> anyhow::Result<()> {
    if let Some(signal) = opts.before_recovery {
        let _ = signal.await;
    }
    if identity.decommissioned {
        // Kubernetes restarts a container that exits, until its pod is removed. Stay alive but
        // never ready, instead of being refused by the seeds and crash-looping.
        shared.decommissioned.store(true, Ordering::SeqCst);
        tracing::warn!(
            "this node was decommissioned and has left the cluster; it will not rejoin. \
             Remove it (scale down), or wipe its data directory to add it back as a new node"
        );
        return Ok(());
    }
    let clock: Arc<dyn Clock> = opts.clock.unwrap_or_else(|| Arc::new(SystemClock));
    let engine_opts = EngineOptions {
        memtable_bytes: config.memtable_bytes,
        sync: match config.wal_sync {
            WalSync::Always => SyncMode::Always,
            WalSync::Interval => {
                SyncMode::Interval(Duration::from_millis(config.wal_sync_interval_ms))
            }
        },
        compaction_threshold: config.compaction_threshold,
        gc_grace: Duration::from_secs(config.gc_grace_secs),
        background: true,
        clock: clock.clone(),
        fsync: !config.unsafe_no_fsync,
        ..EngineOptions::default()
    };
    if config.unsafe_no_fsync {
        tracing::warn!("--unsafe-no-fsync is set: a power loss or OS crash will lose data");
    }
    let storage = open_storage(config.data_dir.clone(), engine_opts).await?;
    let hlc = Hlc::new(identity.tiebreak(), clock, config.max_clock_drift_ms);
    let node = Node::new(NodeParts {
        config,
        identity,
        client_addr,
        peer_addr,
        hlc,
        storage: Arc::new(storage),
        exit: shared.exit.clone(),
        metrics: shared.metrics.clone(),
        transport: opts.transport.expect("set by start_prepared"),
    })?;
    if let Some(last) = previous_last_seen_ms {
        node.check_downtime(last);
    }
    let _ = shared.node.set(node.clone());
    node.start_background();
    node.join().await?;
    shared.set_ready(true);
    tracing::info!("node is ready");
    Ok(())
}

/// Opens storage on a blocking thread. Retries briefly while the directory is still locked,
/// which happens when a crashed in-process node is restarted before its last task ended.
async fn open_storage(dir: std::path::PathBuf, opts: EngineOptions) -> anyhow::Result<Engine> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let (d, o) = (dir.clone(), opts.clone());
        match tokio::task::spawn_blocking(move || Engine::open(d, o)).await? {
            Ok(engine) => return Ok(engine),
            Err(StorageError::Locked(_)) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => return Err(e).context("cannot open storage"),
        }
    }
}
