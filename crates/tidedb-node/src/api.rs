//! The public HTTP API (`/v1/...` and `/health/...`).

use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use tidedb_types::api::{
    DEFAULT_SCAN_LIMIT, ErrorDetail, ErrorResponse, LoadResponse, MAX_LOAD_BYTES, MAX_SCAN_LIMIT,
    ScanRecord, ScanResponse, SnapshotRequest, TIMESTAMP_HEADER, WriteResponse,
};
use tidedb_types::{Consistency, MAX_VALUE_LEN};

use crate::error::RequestError;
use crate::node::Node;
use crate::runtime::Shared;

pub fn router(shared: Arc<Shared>) -> Router {
    let auth = shared.auth.clone();
    let router = Router::new()
        .route("/v1/kv/{key}", get(get_kv).put(put_kv).delete(delete_kv))
        .route("/v1/scan", get(scan))
        .route("/v1/cluster", get(cluster_status))
        .route("/v1/admin/repair", post(admin_repair))
        .route("/v1/admin/cleanup", post(admin_cleanup))
        .route("/v1/admin/decommission", post(admin_decommission))
        .route("/v1/admin/remove/{node_id}", post(admin_remove))
        .route(
            "/v1/admin/snapshots",
            post(create_snapshot).get(list_snapshots),
        )
        .route("/v1/admin/snapshots/{name}", delete(delete_snapshot))
        .route("/v1/admin/snapshots/{name}/{*file}", get(snapshot_file))
        .route(
            "/v1/admin/load",
            post(admin_load).layer(DefaultBodyLimit::max(MAX_LOAD_BYTES)),
        )
        .route("/metrics", get(metrics))
        .route("/health/live", get(live))
        .route("/health/ready", get(ready))
        .fallback(fallback)
        .layer(DefaultBodyLimit::max(MAX_VALUE_LEN + 1))
        .with_state(shared);
    // Added last, so it wraps every route and the fallback and runs before any handler.
    match auth {
        Some(auth) => router.layer(axum::middleware::from_fn_with_state(
            auth,
            crate::auth::require,
        )),
        None => router,
    }
}

/// An error response: `{"error": {"code": "...", "message": "..."}}`.
pub struct ApiError(pub RequestError);

impl From<RequestError> for ApiError {
    fn from(e: RequestError) -> Self {
        ApiError(e)
    }
}

impl ApiError {
    fn status_and_code(&self) -> (StatusCode, &'static str) {
        match &self.0 {
            RequestError::Invalid(_) => (StatusCode::BAD_REQUEST, "invalid_request"),
            RequestError::TooLarge(_) => (StatusCode::PAYLOAD_TOO_LARGE, "too_large"),
            RequestError::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            RequestError::Conflict(_) => (StatusCode::CONFLICT, "conflict"),
            RequestError::InsufficientReplicas { .. } => {
                (StatusCode::SERVICE_UNAVAILABLE, "insufficient_replicas")
            }
            RequestError::Timeout { .. } => (StatusCode::GATEWAY_TIMEOUT, "timeout"),
            RequestError::Unavailable(_) => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
            RequestError::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = self.status_and_code();
        error_response(status, code, self.0.to_string())
    }
}

/// Runs a key-value handler and records its outcome and latency.
async fn timed(
    shared: &Shared,
    op: &'static str,
    f: impl std::future::Future<Output = Result<Response, ApiError>>,
) -> Result<Response, ApiError> {
    let started = std::time::Instant::now();
    let result = f.await;
    let status = match &result {
        Ok(r) if r.status() == StatusCode::NOT_FOUND => "not_found",
        Ok(_) => "ok",
        Err(e) => e.status_and_code().1,
    };
    shared
        .metrics
        .observe_request(op, status, started.elapsed());
    result
}

pub(crate) fn error_response(status: StatusCode, code: &str, message: String) -> Response {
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
    if shared.is_decommissioned() {
        return Err(RequestError::Unavailable(
            "node was decommissioned and has left the cluster".into(),
        )
        .into());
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
        Some(s) => s.parse().map_err(|e: tidedb_types::ParseConsistencyError| {
            RequestError::Invalid(e.to_string()).into()
        }),
    }
}

fn key(path: Result<Path<String>, PathRejection>) -> Result<String, ApiError> {
    let Path(key) = path.map_err(|e| RequestError::Invalid(e.body_text()))?;
    tidedb_types::validate_key(key.as_bytes()).map_err(RequestError::from)?;
    Ok(key)
}

async fn put_kv_inner(
    shared: Arc<Shared>,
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

async fn get_kv_inner(
    shared: Arc<Shared>,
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

async fn delete_kv_inner(
    shared: Arc<Shared>,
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

async fn put_kv(
    State(shared): State<Arc<Shared>>,
    path: Result<Path<String>, PathRejection>,
    query: Result<Query<KvQuery>, QueryRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    timed(
        &shared,
        "put",
        put_kv_inner(shared.clone(), path, query, body),
    )
    .await
}

async fn get_kv(
    State(shared): State<Arc<Shared>>,
    path: Result<Path<String>, PathRejection>,
    query: Result<Query<KvQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    timed(&shared, "get", get_kv_inner(shared.clone(), path, query)).await
}

async fn delete_kv(
    State(shared): State<Arc<Shared>>,
    path: Result<Path<String>, PathRejection>,
    query: Result<Query<KvQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    timed(
        &shared,
        "delete",
        delete_kv_inner(shared.clone(), path, query),
    )
    .await
}

#[derive(Deserialize)]
struct ScanQuery {
    cursor: Option<String>,
    limit: Option<usize>,
    consistency: Option<String>,
    values: Option<bool>,
}

async fn scan_inner(
    shared: Arc<Shared>,
    query: Result<Query<ScanQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(q) = query.map_err(|e| RequestError::Invalid(e.body_text()))?;
    let cursor = match &q.cursor {
        None => crate::scan::Cursor::START,
        Some(c) => crate::scan::Cursor::parse(c).map_err(RequestError::Invalid)?,
    };
    let limit = q.limit.unwrap_or(DEFAULT_SCAN_LIMIT);
    if !(1..=MAX_SCAN_LIMIT).contains(&limit) {
        return Err(RequestError::Invalid(format!(
            "limit must be 1 to {MAX_SCAN_LIMIT}, not {limit}"
        ))
        .into());
    }
    let cl = match q.consistency {
        None => Consistency::default(),
        Some(s) => s
            .parse()
            .map_err(|e: tidedb_types::ParseConsistencyError| {
                RequestError::Invalid(e.to_string())
            })?,
    };
    let values = q.values.unwrap_or(true);
    let node = node(&shared)?;
    let page = node.scan(cursor, limit, cl).await?;
    let records = page
        .records
        .into_iter()
        .map(|r| {
            let (key, key_base64) = match String::from_utf8(r.key) {
                Ok(key) => (Some(key), None),
                Err(e) => (None, Some(BASE64.encode(e.into_bytes()))),
            };
            ScanRecord {
                key,
                key_base64,
                value: values.then(|| BASE64.encode(r.value.unwrap_or_default())),
                timestamp: r.ts.to_string(),
            }
        })
        .collect();
    Ok(json(
        StatusCode::OK,
        &ScanResponse {
            records,
            next: page.next.map(|c| c.to_string()),
        },
    ))
}

/// One page of a scan in token order: `GET /v1/scan?cursor=&limit=&consistency=&values=`.
async fn scan(
    State(shared): State<Arc<Shared>>,
    query: Result<Query<ScanQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    timed(&shared, "scan", scan_inner(shared.clone(), query)).await
}

async fn metrics(State(shared): State<Arc<Shared>>) -> Response {
    let mut out = crate::metrics::Exposition::default();
    shared.metrics.render_into(&mut out);
    out.gauge(
        "tidedb_ready",
        "1 if the node is ready to serve requests, 0 otherwise.",
        if shared.is_ready() { 1.0 } else { 0.0 },
    );
    out.family(
        "tidedb_node_info",
        "gauge",
        "Information about this node; the value is always 1.",
    );
    out.sample(
        "tidedb_node_info",
        &[
            ("node_id", &shared.node_id),
            ("cluster", &shared.cluster),
            ("version", env!("CARGO_PKG_VERSION")),
        ],
        1.0,
    );
    if let Some(auth) = &shared.auth {
        out.gauge(
            "tidedb_auth_token_file_valid",
            "1 while the latest content of the token file is in use, 0 while a changed file that could not be loaded is ignored.",
            if auth.file_valid() { 1.0 } else { 0.0 },
        );
    }
    if let Some(node) = shared.node() {
        node.render_metrics(&mut out);
    }
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; version=0.0.4")],
        out.finish(),
    )
        .into_response()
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

async fn create_snapshot(
    State(shared): State<Arc<Shared>>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let body = body.map_err(|e| RequestError::Invalid(e.body_text()))?;
    let req: SnapshotRequest = serde_json::from_slice(&body)
        .map_err(|e| RequestError::Invalid(format!("expected {{\"name\": \"...\"}}: {e}")))?;
    let node = node(&shared)?;
    Ok(json(
        StatusCode::CREATED,
        &node.take_snapshot(&req.name).await?,
    ))
}

async fn list_snapshots(State(shared): State<Arc<Shared>>) -> Result<Response, ApiError> {
    let node = node(&shared)?;
    Ok(json(StatusCode::OK, &node.list_snapshots().await?))
}

async fn delete_snapshot(
    State(shared): State<Arc<Shared>>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let Path(name) = path.map_err(|e| RequestError::Invalid(e.body_text()))?;
    let node = node(&shared)?;
    node.delete_snapshot(&name).await?;
    Ok(json(
        StatusCode::OK,
        &tidedb_types::api::OperationResponse {
            operation: "delete snapshot".into(),
            status: "deleted".into(),
            detail: Some(name),
        },
    ))
}

/// Streams one file of a snapshot, so a large SSTable never has to fit in memory.
async fn snapshot_file(
    State(shared): State<Arc<Shared>>,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<Response, ApiError> {
    let Path((name, file)) = path.map_err(|e| RequestError::Invalid(e.body_text()))?;
    let node = node(&shared)?;
    let (path, bytes) = node.snapshot_file(&name, &file).await?;
    let f = tokio::fs::File::open(&path)
        .await
        .map_err(|e| RequestError::Internal(format!("snapshot file {file:?}: {e}")))?;
    let body =
        axum::body::Body::from_stream(tokio_util::io::ReaderStream::with_capacity(f, 64 * 1024));
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CONTENT_LENGTH, bytes.to_string()),
        ],
        body,
    )
        .into_response())
}

/// Loads a postcard-encoded `Vec<Record>`, keeping each record's timestamp.
async fn admin_load(
    State(shared): State<Arc<Shared>>,
    query: Result<Query<KvQuery>, QueryRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let cl = consistency(query)?;
    let body = body.map_err(|e| {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            RequestError::TooLarge(format!("a load is at most {MAX_LOAD_BYTES} bytes"))
        } else {
            RequestError::Invalid(e.body_text())
        }
    })?;
    let records: Vec<tidedb_types::Record> = postcard::from_bytes(&body).map_err(|e| {
        RequestError::Invalid(format!(
            "the body is not a postcard-encoded list of records: {e}"
        ))
    })?;
    let node = node(&shared)?;
    let records = node.load(records, cl).await?;
    Ok(json(StatusCode::OK, &LoadResponse { records }))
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
