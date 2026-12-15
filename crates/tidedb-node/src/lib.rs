//! TideDB node: membership, partitioning, replication, repair and the HTTP APIs.
//!
//! [`runtime::RunningNode`] starts a node; the `tidedb-server` binary is a thin wrapper
//! around it, and the integration tests start several of them in one process.

pub mod api;
pub mod auth;
pub mod config;
mod coordinator;
pub mod error;
mod gossip;
pub mod hints;
mod http;
pub mod identity;
pub mod known_members;
pub mod logging;
pub mod membership;
pub mod metrics;
pub mod node;
pub mod peer_api;
pub mod protocol;
pub mod repair;
pub mod ring;
pub mod runtime;
pub mod scan;
mod snapshot;
pub mod tls;
mod topology;
pub mod transport;

pub use config::Config;
pub use runtime::{RunningNode, StartOptions};
