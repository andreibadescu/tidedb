//! The public HTTP API (`/v1/...` and `/health/...`).

use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::{Deserialize, Serialize};
use tidekv_types::api::{ErrorDetail, ErrorResponse, TIMESTAMP_HEADER, WriteResponse};
use tidekv_types::{Consistency, MAX_VALUE_LEN};

use crate::error::RequestError;
use crate::node::Node;
use crate::runtime::Shared;

pub fn router(shared: Arc<Shared>) -> Router {
    Router::new()
        .route("/v1/kv/{key}", get(get_kv).put(put_kv).delete(delete_kv))
        .route("/v1/cluster", get(cluster_status))
        .route("/v1/admin/repair", post(admin_repair))
        .route("/v1/admin/cleanup", post(admin_cleanup))
        .route("/v1/admin/decommission", post(admin_decommission))
        .route("/v1/admin/remove/{node_id}", post(admin_remove))
        .route("/health/live", get(live))
        .route("/health/ready", get(ready))
        .fallback(fallback)
        .layer(DefaultBodyLimit::max(MAX_VALUE_LEN + 1))
        .with_state(shared)
}

/// An error response: `{"error": {"code": "...", "message": "..."}}`.
pub struct ApiError(pub RequestError);

impl From<RequestError> for ApiError {
    fn from(e: RequestError) -> Self {
        ApiError(e)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = match &self.0 {
            RequestError::Invalid(_) => (StatusCode::BAD_REQUEST, "invalid_request"),
            RequestError::TooLarge(_) => (StatusCode::PAYLOAD_TOO_LARGE, "too_large"),
            RequestError::InsufficientReplicas { .. } => {
                (StatusCode::SERVICE_UNAVAILABLE, "insufficient_replicas")
            }
            RequestError::Timeout { .. } => (StatusCode::GATEWAY_TIMEOUT, "timeout"),
            RequestError::Unavailable(_) => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
            RequestError::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
        };
        error_response(status, code, self.0.to_string())
    }
}

fn error_response(status: StatusCode, code: &str, message: String) -> Response {
    json(
        status,
        &ErrorResponse {
            error: ErrorDetail {
                code: code.into(),
                message,
            },
        },
    )
}

pub fn json<T: Serialize>(status: StatusCode, body: &T) -> Response {
    let body = serde_json::to_vec(body).expect("response serializes");
    (status, [(header::CONTENT_TYPE, "application/json")], body).into_response()
}

fn node(shared: &Shared) -> Result<Arc<Node>, ApiError> {
    if shared.is_stopping() {
        return Err(RequestError::Unavailable("node is shutting down".into()).into());
    }
    shared.node().ok_or_else(|| {
        RequestError::Unavailable("node is starting up; storage is still recovering".into()).into()
    })
}

#[derive(Deserialize)]
struct KvQuery {
    consistency: Option<String>,
}

fn consistency(q: Result<Query<KvQuery>, QueryRejection>) -> Result<Consistency, ApiError> {
    let Query(q) = q.map_err(|e| RequestError::Invalid(e.body_text()))?;
    match q.consistency {
        None => Ok(Consistency::default()),
        Some(s) => s.parse().map_err(|e: tidekv_types::ParseConsistencyError| {
            RequestError::Invalid(e.to_string()).into()
        }),
    }
}

fn key(path: Result<Path<String>, PathRejection>) -> Result<String, ApiError> {
    let Path(key) = path.map_err(|e| RequestError::Invalid(e.body_text()))?;
    tidekv_types::validate_key(key.as_bytes()).map_err(RequestError::from)?;
    Ok(key)
}

async fn put_kv(
    State(shared): State<Arc<Shared>>,
    path: Result<Path<String>, PathRejection>,
    query: Result<Query<KvQuery>, QueryRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let key = key(path)?;
    let cl = consistency(query)?;
    let value = body.map_err(|e| {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            RequestError::TooLarge(format!(
                "value is larger than the maximum of {MAX_VALUE_LEN} bytes"
            ))
        } else {
            RequestError::Invalid(e.body_text())
        }
    })?;
    if value.len() > MAX_VALUE_LEN {
        return Err(RequestError::TooLarge(format!(
            "value is {} bytes; the maximum is {MAX_VALUE_LEN}",
            value.len()
        ))
        .into());
    }
    let node = node(&shared)?;
    let out = node
        .write(key.clone().into_bytes(), Some(value.to_vec()), cl)
        .await?;
    Ok(json(
        StatusCode::OK,
        &WriteResponse {
            key,
            timestamp: out.ts.to_string(),
            acks: out.acks,
        },
    ))
}

async fn get_kv(
    State(shared): State<Arc<Shared>>,
    path: Result<Path<String>, PathRejection>,
    query: Result<Query<KvQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let key = key(path)?;
    let cl = consistency(query)?;
    let node = node(&shared)?;
    match node.read(key.clone().into_bytes(), cl).await? {
        Some(record) if !record.is_tombstone() => Ok((
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "application/octet-stream".to_string()),
                (TIMESTAMP_HEADER.parse().unwrap(), record.ts.to_string()),
            ],
            record.value.unwrap_or_default(),
        )
            .into_response()),
        _ => Ok(error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            format!("key {key:?} not found"),
        )),
    }
}

async fn delete_kv(
    State(shared): State<Arc<Shared>>,
    path: Result<Path<String>, PathRejection>,
    query: Result<Query<KvQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let key = key(path)?;
    let cl = consistency(query)?;
    let node = node(&shared)?;
    let out = node.write(key.clone().into_bytes(), None, cl).await?;
    Ok(json(
        StatusCode::OK,
        &WriteResponse {
            key,
            timestamp: out.ts.to_string(),
            acks: out.acks,
        },
    ))
}

async fn cluster_status(State(shared): State<Arc<Shared>>) -> Result<Response, ApiError> {
    let node = node(&shared)?;
    Ok(json(StatusCode::OK, &node.cluster_status()))
}

async fn admin_repair(State(shared): State<Arc<Shared>>) -> Result<Response, ApiError> {
    let node = node(&shared)?;
    Ok(json(StatusCode::ACCEPTED, &node.repair(false).await))
}

async fn admin_cleanup(State(shared): State<Arc<Shared>>) -> Result<Response, ApiError> {
    let node = node(&shared)?;
    Ok(json(StatusCode::ACCEPTED, &node.cleanup().await?))
}

async fn admin_decommission(State(shared): State<Arc<Shared>>) -> Result<Response, ApiError> {
    let node = node(&shared)?;
    Ok(json(StatusCode::ACCEPTED, &node.decommission().await?))
}

async fn admin_remove(
    State(shared): State<Arc<Shared>>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let Path(id) = path.map_err(|e| RequestError::Invalid(e.body_text()))?;
    let id = uuid::Uuid::parse_str(&id)
        .map_err(|_| RequestError::Invalid(format!("{id:?} is not a node ID")))?;
    let node = node(&shared)?;
    Ok(json(StatusCode::ACCEPTED, &node.remove_member(id).await?))
}

#[derive(Serialize)]
struct Health {
    status: &'static str,
}

async fn live() -> Response {
    json(StatusCode::OK, &Health { status: "live" })
}

async fn ready(State(shared): State<Arc<Shared>>) -> Response {
    if shared.is_ready() {
        json(StatusCode::OK, &Health { status: "ready" })
    } else {
        json(
            StatusCode::SERVICE_UNAVAILABLE,
            &Health {
                status: "not ready",
            },
        )
    }
}

async fn fallback() -> Response {
    error_response(
        StatusCode::NOT_FOUND,
        "not_found",
        "no such endpoint".into(),
    )
}
