//! `tidekv-server`: runs one TideKV node.

use std::process::ExitCode;

use clap::Parser;
use tidekv_node::runtime::{self, RunningNode, StartOptions};
use tidekv_node::{Config, logging};
use tokio::signal::unix::{SignalKind, signal};

#[tokio::main]
async fn main() -> ExitCode {
    let config = Config::parse();
    if let Err(e) = config.validate() {
        eprintln!("error: {e}");
        return ExitCode::from(2);
    }
    let prepared = match runtime::prepare(config) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e:#}");
            return ExitCode::FAILURE;
        }
    };
    let c = &prepared.config;
    if let Err(e) = logging::init(
        c.log_format,
        c.log_level.as_deref(),
        &prepared.identity.node_id.to_string(),
    ) {
        eprintln!("error: {e:#}");
        return ExitCode::FAILURE;
    }
    match run(prepared).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = format!("{e:#}"), "node failed");
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(prepared: runtime::Prepared) -> anyhow::Result<()> {
    let mut sigterm = signal(SignalKind::terminate())?;
    let mut sigint = signal(SignalKind::interrupt())?;
    let mut node = RunningNode::start_prepared(prepared, StartOptions::default()).await?;
    tokio::select! {
        result = node.wait_started() => {
            if let Err(e) = result {
                let _ = node.shutdown().await;
                return Err(e);
            }
        }
        _ = sigterm.recv() => return node.shutdown().await,
        _ = sigint.recv() => return node.shutdown().await,
    }
    tokio::select! {
        _ = sigterm.recv() => tracing::info!("received SIGTERM"),
        _ = sigint.recv() => tracing::info!("received SIGINT"),
        _ = node.exit_requested() => tracing::info!("node left the cluster; exiting"),
    }
    node.shutdown().await
}
