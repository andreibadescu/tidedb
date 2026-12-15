//! `tidedb-operator`: runs the operator for one TideDBCluster, or prints the CRD.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::{Parser, Subcommand};
use futures::StreamExt;
use kube::runtime::controller::{Action, Controller};
use kube::runtime::watcher;
use kube::{Api, Client};
use tidedb_node::config::LogFormat;
use tidedb_operator::crd::{self, TideDBCluster};
use tidedb_operator::health::{self, Health};
use tidedb_operator::k8s::KubeApi;
use tidedb_operator::nodes::HttpNodes;
use tidedb_operator::reconcile::Reconciler;

#[derive(Parser)]
#[command(
    name = "tidedb-operator",
    version,
    about = "Scales a TideDB cluster on Kubernetes, decommissioning nodes before removing their pods",
    max_term_width = 100
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the operator for one TideDBCluster (inside the Kubernetes cluster).
    Run(RunArgs),
    /// Print the TideDBCluster custom resource definition (CRD) as YAML.
    Crd,
}

#[derive(clap::Args)]
struct RunArgs {
    /// Name of the TideDBCluster to manage.
    #[arg(long, env = "TIDEDB_OPERATOR_CLUSTER")]
    cluster: String,
    /// Namespace of the TideDBCluster [default: the service account's namespace].
    #[arg(long, env = "POD_NAMESPACE")]
    namespace: Option<String>,
    /// The nodes' client Service, such as https://tidedb.db.svc:7070.
    #[arg(long, env = "TIDEDB_NODE")]
    node: String,
    /// CA certificate to trust for https:// nodes.
    #[arg(long, env = "TIDEDB_CA_CERT")]
    ca_cert: Option<PathBuf>,
    /// File with an admin token, read again for every request (nodes with --auth-tokens).
    #[arg(long, env = "TIDEDB_TOKEN_FILE")]
    token_file: Option<PathBuf>,
    /// Name of this operator's pod, shown in events.
    #[arg(long, env = "POD_NAME")]
    pod_name: Option<String>,
    /// Address for the health endpoints GET /health/live and /health/ready, as host:port.
    #[arg(
        long,
        env = "TIDEDB_OPERATOR_HEALTH_LISTEN",
        default_value = "127.0.0.1:8080"
    )]
    health_listen: String,
    /// Log format.
    #[arg(long, env = "TIDEDB_LOG_FORMAT", value_enum, default_value_t = LogFormat::Text)]
    log_format: LogFormat,
    /// Log level or filter, such as info or tidedb_operator=debug [default: info, or RUST_LOG].
    #[arg(long, env = "TIDEDB_LOG_LEVEL")]
    log_level: Option<String>,
}

/// A failed pass, as the controller expects errors.
#[derive(Debug)]
struct Failed(anyhow::Error);

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for Failed {}

type Operator = Reconciler<KubeApi, HttpNodes>;

async fn run(args: RunArgs) -> anyhow::Result<()> {
    tidedb_node::logging::init(args.log_format, args.log_level.as_deref(), "operator")?;
    let client = Client::try_default().await?;
    let namespace = args
        .namespace
        .unwrap_or_else(|| client.default_namespace().to_string());
    let nodes = HttpNodes::new(&args.node, args.ca_cert.as_deref(), args.token_file)?;
    let kube = KubeApi::new(client.clone(), &namespace, &args.cluster, args.pod_name);
    let health = Arc::new(Health::new(health::STUCK_AFTER));
    let listener = tokio::net::TcpListener::bind(&args.health_listen)
        .await
        .with_context(|| format!("cannot listen on --health-listen {}", args.health_listen))?;
    let health_addr = listener.local_addr()?;
    let server = tokio::spawn({
        let health = health.clone();
        async move {
            if let Err(e) = health::serve(listener, health).await {
                tracing::error!(error = %e, "the health endpoints stopped");
            }
        }
    });
    let operator: Arc<Operator> =
        Arc::new(Reconciler::new(Arc::new(kube), Arc::new(nodes)).with_health(health));
    tracing::info!(
        cluster = %args.cluster,
        %namespace,
        node = %args.node,
        health = %health_addr,
        version = env!("CARGO_PKG_VERSION"),
        "TideDB operator starting"
    );
    // Watch the one resource; each pass requeues itself (every 2 s while busy, 30 s when stable).
    let clusters: Api<TideDBCluster> = Api::namespaced(client, &namespace);
    let only = watcher::Config::default().fields(&format!("metadata.name={}", args.cluster));
    Controller::new(clusters, only)
        .shutdown_on_signal()
        .run(
            |_cluster, operator: Arc<Operator>| async move {
                operator
                    .reconcile()
                    .await
                    .map(Action::requeue)
                    .map_err(Failed)
            },
            |_cluster, error, _| {
                tracing::warn!(error = %error, "reconcile failed; retrying in 5 s");
                Action::requeue(Duration::from_secs(5))
            },
            operator,
        )
        .for_each(|_| async {})
        .await;
    server.abort();
    tracing::info!("TideDB operator stopped");
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Crd => crd::crd_yaml().map(|yaml| print!("{yaml}")),
        Command::Run(args) => run(args).await,
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
