//! Node configuration. Every setting is a command-line flag and a `TIDEDB_*` environment
//! variable. A flag beats the environment variable, which beats the default.

use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, ValueEnum};

use crate::ring::{Replication, valid_location_name};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum WalSync {
    /// Fsync before acknowledging each write (group commit batches them). Survives power loss.
    Always,
    /// Fsync every --wal-sync-interval-ms. Survives a process crash; a power loss can lose the last interval.
    Interval,
}

/// Which APIs are served over TLS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TlsMode {
    /// Plain HTTP on both APIs.
    Off,
    /// HTTPS on the client API; the peer API stays plain.
    Client,
    /// Mutual TLS on the peer API; the client API stays plain.
    Peer,
    /// HTTPS on the client API and mutual TLS on the peer API.
    All,
}

impl TlsMode {
    /// True if the client API uses HTTPS.
    pub fn client(self) -> bool {
        matches!(self, TlsMode::Client | TlsMode::All)
    }
    /// True if the peer API uses mutual TLS.
    pub fn peer(self) -> bool {
        matches!(self, TlsMode::Peer | TlsMode::All)
    }
    fn name(self) -> &'static str {
        match self {
            TlsMode::Off => "off",
            TlsMode::Client => "client",
            TlsMode::Peer => "peer",
            TlsMode::All => "all",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LogFormat {
    Text,
    Json,
}

#[derive(Debug, Clone, Parser)]
#[command(
    name = "tidedb-server",
    version,
    about = "TideDB database node",
    max_term_width = 100
)]
pub struct Config {
    /// Address of the client HTTP API (`/v1/...`, `/health/...`).
    #[arg(long, env = "TIDEDB_LISTEN", default_value = "127.0.0.1:7070")]
    pub listen: String,

    /// Address of the node-to-node API (gossip, replication, repair).
    #[arg(long, env = "TIDEDB_PEER_LISTEN", default_value = "127.0.0.1:7071")]
    pub peer_listen: String,

    /// Peer address other nodes use to reach this node, as host:port [default: the bound --peer-listen address].
    #[arg(long, env = "TIDEDB_ADVERTISE")]
    pub advertise: Option<String>,

    /// Client API address shown in cluster status [default: the bound --listen address].
    #[arg(long, env = "TIDEDB_ADVERTISE_CLIENT")]
    pub advertise_client: Option<String>,

    /// Directory for SSTables, the write-ahead log, hints and the node identity.
    #[arg(long, env = "TIDEDB_DATA_DIR", default_value = "./data")]
    pub data_dir: PathBuf,

    /// Name of the cluster. A node refuses to join a cluster with a different name.
    #[arg(long, env = "TIDEDB_CLUSTER_NAME", default_value = "tidedb")]
    pub cluster_name: String,

    /// Failure domain of this node (a rack or availability zone): the copies of a key go to
    /// different zones first. Empty: no zone. Fixed when the data directory is created.
    #[arg(
        long,
        env = "TIDEDB_ZONE",
        default_value = "",
        hide_default_value = true
    )]
    pub zone: String,

    /// Region of this node (a data centre, far from the others; zones are places inside it):
    /// each region holds its own copies. Empty: no region. Fixed when the data directory is
    /// created.
    #[arg(
        long,
        env = "TIDEDB_REGION",
        default_value = "",
        hide_default_value = true
    )]
    pub region: String,

    /// Comma-separated peer addresses of seed nodes used to join the cluster. Empty, or only
    /// this node's own address: start a new cluster.
    #[arg(long, env = "TIDEDB_SEEDS", value_delimiter = ',')]
    pub seeds: Vec<String>,

    /// Copies of every key: a number N (N copies in each region; without regions, N copies), or
    /// a list REGION=N,... such as eu-west=3,us-east=2 (regions not listed hold none). Must be
    /// the same on every node.
    #[arg(long, env = "TIDEDB_REPLICATION_FACTOR", default_value = "3")]
    pub replication_factor: Replication,

    /// Positions on the hash ring per node (virtual nodes). Must be the same on every node.
    #[arg(long, env = "TIDEDB_VNODES", default_value_t = 128)]
    pub vnodes: usize,

    /// Time a coordinator waits for replicas before failing a request.
    #[arg(long, env = "TIDEDB_REQUEST_TIMEOUT_MS", default_value_t = 2_000)]
    pub request_timeout_ms: u64,

    /// Time between gossip rounds.
    #[arg(long, env = "TIDEDB_GOSSIP_INTERVAL_MS", default_value_t = 1_000)]
    pub gossip_interval_ms: u64,

    /// A peer with no new heartbeat for this long is marked down.
    #[arg(long, env = "TIDEDB_FAILURE_TIMEOUT_MS", default_value_t = 5_000)]
    pub failure_timeout_ms: u64,

    /// Time between attempts to deliver stored hints.
    #[arg(long, env = "TIDEDB_HINT_INTERVAL_MS", default_value_t = 10_000)]
    pub hint_interval_ms: u64,

    /// Hints older than this are dropped; anti-entropy repairs those keys instead.
    #[arg(long, env = "TIDEDB_MAX_HINT_WINDOW_SECS", default_value_t = 3 * 3600)]
    pub max_hint_window_secs: u64,

    /// Largest hint file per target node.
    #[arg(long, env = "TIDEDB_MAX_HINT_BYTES", default_value_t = 64 * 1024 * 1024)]
    pub max_hint_bytes: u64,

    /// Time between background anti-entropy repairs. 0 disables periodic repair.
    #[arg(long, env = "TIDEDB_REPAIR_INTERVAL_SECS", default_value_t = 600)]
    pub repair_interval_secs: u64,

    /// Pause between ranges during repair, so repair yields to client traffic.
    #[arg(long, env = "TIDEDB_REPAIR_PAUSE_MS", default_value_t = 10)]
    pub repair_pause_ms: u64,

    /// When the write-ahead log is forced to disk.
    #[arg(long, env = "TIDEDB_WAL_SYNC", value_enum, default_value_t = WalSync::Always)]
    pub wal_sync: WalSync,

    /// Fsync period for --wal-sync interval.
    #[arg(long, env = "TIDEDB_WAL_SYNC_INTERVAL_MS", default_value_t = 100)]
    pub wal_sync_interval_ms: u64,

    /// Memtable size that triggers a flush to an SSTable.
    #[arg(long, env = "TIDEDB_MEMTABLE_BYTES", default_value_t = 4 * 1024 * 1024)]
    pub memtable_bytes: usize,

    /// Number of similar-sized SSTables that triggers a compaction.
    #[arg(long, env = "TIDEDB_COMPACTION_THRESHOLD", default_value_t = 4)]
    pub compaction_threshold: usize,

    /// Tombstone grace period. Tombstones older than this are purged by compaction. A node
    /// down for longer than this must be wiped before it rejoins.
    #[arg(long, env = "TIDEDB_GC_GRACE_SECS", default_value_t = 10 * 24 * 3600)]
    pub gc_grace_secs: u64,

    /// Warn when a received timestamp is this far ahead of the local clock.
    #[arg(long, env = "TIDEDB_MAX_CLOCK_DRIFT_MS", default_value_t = 60_000)]
    pub max_clock_drift_ms: u64,

    /// On shutdown, time to let in-flight requests finish.
    #[arg(long, env = "TIDEDB_DRAIN_TIMEOUT_MS", default_value_t = 10_000)]
    pub drain_timeout_ms: u64,

    /// How long a removed node is remembered, so stale gossip cannot bring it back.
    #[arg(long, env = "TIDEDB_LEFT_RETENTION_SECS", default_value_t = 3 * 24 * 3600)]
    pub left_retention_secs: u64,

    /// Which APIs use TLS: the client API (HTTPS), the peer API (mutual TLS between nodes), both or neither.
    #[arg(long, env = "TIDEDB_TLS", value_enum, default_value_t = TlsMode::Off)]
    pub tls: TlsMode,

    /// The node's certificate chain, PEM. It must name every address the node is reached by.
    #[arg(long, env = "TIDEDB_TLS_CERT")]
    pub tls_cert: Option<PathBuf>,

    /// The private key for --tls-cert, PEM.
    #[arg(long, env = "TIDEDB_TLS_KEY")]
    pub tls_key: Option<PathBuf>,

    /// CA certificate(s) that sign the cluster's node certificates, PEM. Required for --tls peer and all.
    #[arg(long, env = "TIDEDB_TLS_CA")]
    pub tls_ca: Option<PathBuf>,

    /// Token file: turns on authentication of client requests. One token per line as `NAME ROLE
    /// sha256:HEX`; re-read when it changes. Without it the client API is open.
    #[arg(long, env = "TIDEDB_AUTH_TOKENS")]
    pub auth_tokens: Option<PathBuf>,

    /// Log format.
    #[arg(long, env = "TIDEDB_LOG_FORMAT", value_enum, default_value_t = LogFormat::Text)]
    pub log_format: LogFormat,

    /// Log level or filter, e.g. `info` or `tidedb_node=debug` [default: $RUST_LOG, else info].
    #[arg(long, env = "TIDEDB_LOG_LEVEL")]
    pub log_level: Option<String>,

    /// UNSAFE: never fsync. A power loss or OS crash loses data. For tests and throwaway clusters only.
    #[arg(long, env = "TIDEDB_UNSAFE_NO_FSYNC")]
    pub unsafe_no_fsync: bool,
}

impl Config {
    /// The defaults, with the given data directory. Ignores `TIDEDB_*` environment variables.
    pub fn with_data_dir(data_dir: impl Into<PathBuf>) -> Self {
        use clap::{CommandFactory, FromArgMatches};
        let matches = Config::command()
            .mut_args(|a| a.env(None))
            .get_matches_from(["tidedb-server"]);
        let mut c = Config::from_arg_matches(&matches).expect("defaults parse");
        c.data_dir = data_dir.into();
        c
    }

    /// Checks ranges and cross-field rules. The error names the offending setting.
    pub fn validate(&self) -> Result<(), String> {
        let bad = |name: &str, value: &dyn std::fmt::Display, rule: &str| {
            Err(format!("invalid value '{value}' for --{name}: {rule}"))
        };
        for (name, addr) in [("listen", &self.listen), ("peer-listen", &self.peer_listen)] {
            if addr.parse::<std::net::SocketAddr>().is_err() {
                return bad(name, addr, "expected ip:port, e.g. 0.0.0.0:7070");
            }
        }
        for (name, addr) in [
            ("advertise", &self.advertise),
            ("advertise-client", &self.advertise_client),
        ] {
            if let Some(a) = addr
                && !is_host_port(a)
            {
                return bad(name, a, "expected host:port");
            }
        }
        if let Some(seed) = self.seeds.iter().find(|s| !is_host_port(s)) {
            return bad(
                "seeds",
                seed,
                "expected a comma-separated list of host:port",
            );
        }
        if self.cluster_name.is_empty() {
            return bad("cluster-name", &"", "must not be empty");
        }
        for (name, value) in [("zone", &self.zone), ("region", &self.region)] {
            if !valid_location_name(value) {
                return bad(
                    name,
                    value,
                    "expected at most 64 ASCII letters, digits, '-', '_' and '.'",
                );
            }
        }
        // The number and the list are checked when the flag is parsed; a list must name this
        // node's region, or the node could never hold data.
        if let Replication::PerRegion(list) = &self.replication_factor
            && !list.contains_key(&self.region)
        {
            return bad(
                "region",
                &self.region,
                &format!(
                    "--replication-factor {} gives copies only to the regions it lists; set --region to one of them",
                    self.replication_factor
                ),
            );
        }
        if !(1..=4096).contains(&self.vnodes) {
            return bad("vnodes", &self.vnodes, "must be between 1 and 4096");
        }
        for (name, v) in [
            ("request-timeout-ms", self.request_timeout_ms),
            ("gossip-interval-ms", self.gossip_interval_ms),
            ("failure-timeout-ms", self.failure_timeout_ms),
            ("hint-interval-ms", self.hint_interval_ms),
            ("wal-sync-interval-ms", self.wal_sync_interval_ms),
        ] {
            if v == 0 {
                return bad(name, &v, "must be greater than 0");
            }
        }
        if self.failure_timeout_ms <= self.gossip_interval_ms * 2 {
            return bad(
                "failure-timeout-ms",
                &self.failure_timeout_ms,
                "must be more than twice --gossip-interval-ms, or healthy nodes would be marked down",
            );
        }
        if self.memtable_bytes < 64 * 1024 {
            return bad(
                "memtable-bytes",
                &self.memtable_bytes,
                "must be at least 65536",
            );
        }
        if self.compaction_threshold < 2 {
            return bad(
                "compaction-threshold",
                &self.compaction_threshold,
                "must be at least 2",
            );
        }
        let mode = self.tls;
        for (name, path, needed) in [
            ("tls-cert", &self.tls_cert, mode != TlsMode::Off),
            ("tls-key", &self.tls_key, mode != TlsMode::Off),
            ("tls-ca", &self.tls_ca, mode.peer()),
        ] {
            if needed && path.is_none() {
                return Err(format!("--{name} is required with --tls {}", mode.name()));
            }
        }
        if self
            .auth_tokens
            .as_ref()
            .is_some_and(|p| p.as_os_str().is_empty())
        {
            return bad("auth-tokens", &"", "expected the path of a token file");
        }
        Ok(())
    }

    pub fn request_timeout(&self) -> Duration {
        Duration::from_millis(self.request_timeout_ms)
    }
    pub fn gossip_interval(&self) -> Duration {
        Duration::from_millis(self.gossip_interval_ms)
    }
    pub fn failure_timeout(&self) -> Duration {
        Duration::from_millis(self.failure_timeout_ms)
    }
    pub fn hint_interval(&self) -> Duration {
        Duration::from_millis(self.hint_interval_ms)
    }
    pub fn drain_timeout(&self) -> Duration {
        Duration::from_millis(self.drain_timeout_ms)
    }
}

fn is_host_port(s: &str) -> bool {
    match s.rsplit_once(':') {
        Some((host, port)) => !host.is_empty() && port.parse::<u16>().is_ok(),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Config {
        Config::try_parse_from(std::iter::once("tidedb-server").chain(args.iter().copied()))
            .unwrap()
    }

    #[test]
    fn defaults_are_valid() {
        let c = Config::with_data_dir("/tmp/x");
        assert_eq!(c.listen, "127.0.0.1:7070");
        assert_eq!(c.replication_factor, Replication::Each(3));
        assert_eq!(c.vnodes, 128);
        assert_eq!(c.wal_sync, WalSync::Always);
        c.validate().unwrap();
    }

    // Environment variables are process-wide, so all env checks live in one test.
    #[test]
    fn environment_configures_and_flags_override() {
        // SAFETY: no other test in this binary reads or writes these variables.
        unsafe {
            std::env::set_var("TIDEDB_LISTEN", "0.0.0.0:7071");
            std::env::set_var("TIDEDB_SEEDS", "a:1,b:2");
            std::env::set_var("TIDEDB_WAL_SYNC", "interval");
        }
        let from_env = parse(&[]);
        let overridden = parse(&["--listen", "0.0.0.0:7072"]);
        unsafe {
            std::env::remove_var("TIDEDB_LISTEN");
            std::env::remove_var("TIDEDB_SEEDS");
            std::env::remove_var("TIDEDB_WAL_SYNC");
        }
        assert_eq!(from_env.listen, "0.0.0.0:7071");
        assert_eq!(from_env.seeds, vec!["a:1", "b:2"]);
        assert_eq!(from_env.wal_sync, WalSync::Interval);
        assert_eq!(overridden.listen, "0.0.0.0:7072");
    }

    #[test]
    fn invalid_values_name_the_setting() {
        let try_parse = |args: &[&str]| {
            Config::try_parse_from(std::iter::once("tidedb-server").chain(args.iter().copied()))
        };
        for bad in ["0", "65", "eu=0", "eu=2,eu=3", "=2", "eu=two", "eu=2,"] {
            let err = try_parse(&["--replication-factor", bad, "--region", "eu"])
                .unwrap_err()
                .to_string();
            assert!(err.contains("--replication-factor"), "{bad}: {err}");
        }
        for region in ["ap", ""] {
            let err = parse(&["--replication-factor", "eu=2,us=1", "--region", region])
                .validate()
                .unwrap_err();
            assert!(
                err.contains("--region") && err.contains("eu=2,us=1"),
                "{err}"
            );
        }
        let c = parse(&["--replication-factor", "us=1,eu=2", "--region", "us"]);
        assert_eq!(c.validate(), Ok(()));
        assert_eq!(c.replication_factor.to_string(), "eu=2,us=1");
        assert_eq!(
            parse(&["--replication-factor", "5"]).replication_factor,
            Replication::Each(5)
        );
        let long = "r".repeat(65);
        for region in [long.as_str(), "eu west", "eu/1", "régió"] {
            let err = parse(&["--region", region]).validate().unwrap_err();
            assert!(err.contains("--region"), "{err}");
        }
        for region in ["", "eu-west-1", "dc_2.b", &"r".repeat(64)] {
            let c = parse(&["--region", region]);
            assert_eq!(c.validate(), Ok(()), "{region}");
            assert_eq!(c.region, region);
        }
        let err = parse(&["--listen", "nonsense"]).validate().unwrap_err();
        assert!(err.contains("--listen"), "{err}");
        let err = parse(&["--seeds", "ok:1,broken"]).validate().unwrap_err();
        assert!(err.contains("--seeds") && err.contains("broken"), "{err}");
        let err = parse(&[
            "--gossip-interval-ms",
            "1000",
            "--failure-timeout-ms",
            "1500",
        ])
        .validate()
        .unwrap_err();
        assert!(err.contains("failure-timeout-ms"), "{err}");
        let long = "z".repeat(65);
        for zone in [long.as_str(), "eu west", "rack/1", "zoné"] {
            let err = parse(&["--zone", zone]).validate().unwrap_err();
            assert!(err.contains("--zone"), "{err}");
        }
        for zone in ["", "eu-west-1a", "rack_7.row-2", &"z".repeat(64)] {
            let c = parse(&["--zone", zone]);
            assert_eq!(c.validate(), Ok(()), "{zone}");
            assert_eq!(c.zone, zone);
        }
    }

    #[test]
    fn tls_modes_require_their_files() {
        assert_eq!(Config::with_data_dir("/tmp/x").tls, TlsMode::Off);
        let err = parse(&["--tls", "client"]).validate().unwrap_err();
        assert!(err.contains("--tls-cert"), "{err}");
        let err = parse(&["--tls", "client", "--tls-cert", "c.pem"])
            .validate()
            .unwrap_err();
        assert!(err.contains("--tls-key"), "{err}");
        parse(&[
            "--tls",
            "client",
            "--tls-cert",
            "c.pem",
            "--tls-key",
            "k.pem",
        ])
        .validate()
        .unwrap();
        for mode in ["peer", "all"] {
            let err = parse(&["--tls", mode, "--tls-cert", "c.pem", "--tls-key", "k.pem"])
                .validate()
                .unwrap_err();
            assert!(err.contains("--tls-ca") && err.contains(mode), "{err}");
        }
        let c = parse(&[
            "--tls",
            "all",
            "--tls-cert",
            "c.pem",
            "--tls-key",
            "k.pem",
            "--tls-ca",
            "ca.pem",
        ]);
        c.validate().unwrap();
        assert!(c.tls.client() && c.tls.peer());
        assert!(!TlsMode::Peer.client() && !TlsMode::Client.peer());
    }
}
