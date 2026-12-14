//! TideKV node: membership, partitioning, replication, repair and the HTTP APIs.
//!
//! [`runtime::RunningNode`] starts a node; the `tidekv-server` binary is a thin wrapper
//! around it, and the integration tests start several of them in one process.

pub mod api;
pub mod config;
pub mod error;
mod http;
pub mod identity;
pub mod logging;
pub mod node;
pub mod peer_api;
pub mod ring;
pub mod runtime;

pub use config::Config;
pub use runtime::{RunningNode, StartOptions};
