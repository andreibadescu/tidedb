//! The internal node-to-node HTTP API (`/internal/v1/...`). Bodies are postcard-encoded.

use std::future::Future;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::node::Node;
use crate::protocol::*;
use crate::runtime::Shared;

pub fn router(shared: Arc<Shared>) -> Router {
    Router::new()
        .route("/internal/v1/ping", get(|| async { "pong" }))
        .route(GOSSIP, post(gossip))
        .route(JOIN, post(join))
        .route(WRITE, post(replica_write))
        .route(READ, post(replica_read))
        .route(MERKLE, post(merkle))
        .route(FETCH, post(fetch))
        .route(SCAN, post(scan))
        .layer(DefaultBodyLimit::max(256 * 1024 * 1024))
        .with_state(shared)
}

/// Decodes the request, runs `f` on the node and encodes the reply.
async fn handle<Req, Resp, F, Fut>(shared: &Shared, body: Bytes, f: F) -> Response
where
    Req: DeserializeOwned,
    Resp: Serialize,
    F: FnOnce(Arc<Node>, Req) -> Fut,
    Fut: Future<Output = Result<Resp, String>>,
{
    let Some(node) = shared.node() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "node is starting up").into_response();
    };
    let req: Req = match postcard::from_bytes(&body) {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                format!("cannot decode request: {e}"),
            )
                .into_response();
        }
    };
    match f(node, req).await {
        Ok(resp) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/octet-stream")],
            postcard::to_allocvec(&resp).expect("replies serialize"),
        )
            .into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

async fn gossip(State(shared): State<Arc<Shared>>, body: Bytes) -> Response {
    handle(&shared, body, |node, msg: GossipMsg| async move {
        node.handle_gossip(msg)
    })
    .await
}

async fn join(State(shared): State<Arc<Shared>>, body: Bytes) -> Response {
    handle(&shared, body, |node, req: JoinRequest| async move {
        Ok(node.handle_join(req))
    })
    .await
}

async fn replica_write(State(shared): State<Arc<Shared>>, body: Bytes) -> Response {
    handle(&shared, body, |node, req: ReplicaWrite| async move {
        node.handle_replica_write(req).await
    })
    .await
}

async fn replica_read(State(shared): State<Arc<Shared>>, body: Bytes) -> Response {
    handle(&shared, body, |node, req: ReplicaRead| async move {
        node.handle_replica_read(req).await
    })
    .await
}

async fn merkle(State(shared): State<Arc<Shared>>, body: Bytes) -> Response {
    handle(&shared, body, |node, req: MerkleRequest| async move {
        node.handle_merkle(req).await
    })
    .await
}

async fn fetch(State(shared): State<Arc<Shared>>, body: Bytes) -> Response {
    handle(&shared, body, |node, req: FetchRequest| async move {
        node.handle_fetch(req).await
    })
    .await
}

async fn scan(State(shared): State<Arc<Shared>>, body: Bytes) -> Response {
    handle(&shared, body, |node, req: ReplicaScan| async move {
        node.handle_replica_scan(req).await
    })
    .await
}
