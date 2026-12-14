//! The internal node-to-node HTTP API (`/internal/v1/...`).

use std::sync::Arc;

use axum::Router;
use axum::routing::get;

use crate::runtime::Shared;

pub fn router(shared: Arc<Shared>) -> Router {
    Router::new()
        .route("/internal/v1/ping", get(|| async { "pong" }))
        .with_state(shared)
}
