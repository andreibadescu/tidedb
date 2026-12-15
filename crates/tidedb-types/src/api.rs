//! JSON bodies of the public HTTP API (`/v1/...`). Shared by the node and the CLI.

use serde::{Deserialize, Serialize};

/// Header that carries a value's timestamp on `GET /v1/kv/{key}`.
pub const TIMESTAMP_HEADER: &str = "x-tidedb-timestamp";

/// Response to `PUT` and `DELETE /v1/kv/{key}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteResponse {
    pub key: String,
    /// Timestamp of the write, in `wall_ms.logical.node` form.
    pub timestamp: String,
    /// Replicas that acknowledged before the response was sent.
    pub acks: usize,
}

/// Body of every error response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub error: ErrorDetail,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorDetail {
    /// One of `invalid_request`, `not_found`, `too_large`, `insufficient_replicas`,
    /// `timeout`, `unavailable`, `internal`.
    pub code: String,
    pub message: String,
}

/// Response to `GET /v1/cluster`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClusterStatus {
    pub cluster_name: String,
    /// The most copies of a key any region holds (with one region: the replication factor).
    pub replication_factor: usize,
    /// The replication setting as given: `3`, or a list such as `eu=3,us=2`. Empty from 0.2 nodes.
    #[serde(default)]
    pub replication: String,
    pub vnodes: usize,
    /// The node that answered.
    pub node_id: String,
    pub members: Vec<MemberStatus>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MemberStatus {
    pub node_id: String,
    /// Client API address.
    pub address: String,
    pub peer_address: String,
    /// The member's zone (rack or availability zone); empty without one or from a 0.2 node.
    #[serde(default)]
    pub zone: String,
    /// The member's region; empty without one or from an older node.
    #[serde(default)]
    pub region: String,
    /// `joining`, `up`, `down`, `leaving` or `left`, as seen by the answering node.
    pub status: String,
    pub generation: u64,
    /// Number of ring positions (virtual nodes).
    pub positions: usize,
    /// Share of the ring this member is primary for, in percent.
    pub ring_share: f64,
}

/// Result of `POST /v1/admin/repair`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairReport {
    /// Number of (range, peer) pairs compared.
    pub ranges_compared: usize,
    /// Pairs whose fingerprints already matched.
    pub ranges_in_sync: usize,
    /// Records copied in either direction.
    pub records_transferred: usize,
    /// Pairs that could not be compared because the peer was unreachable.
    pub errors: usize,
}

/// Result of `POST /v1/admin/cleanup`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupReport {
    pub records_removed: u64,
}

/// Generic result of an admin operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationResponse {
    pub operation: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// A file of a node snapshot: its path inside the snapshot (`MANIFEST`, `sst/000042.sst`) and
/// its size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotFileInfo {
    pub path: String,
    pub bytes: u64,
}

/// A node snapshot (`POST` and `GET /v1/admin/snapshots`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotInfo {
    pub node_id: String,
    pub name: String,
    /// Creation time, in milliseconds since the Unix epoch.
    pub created_ms: u64,
    pub files: Vec<SnapshotFileInfo>,
}

/// Body of `POST /v1/admin/snapshots`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRequest {
    pub name: String,
}

/// Response to `POST /v1/admin/load`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadResponse {
    pub records: usize,
}

/// One record of a scan page (`GET /v1/scan`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanRecord {
    /// The key, if it is UTF-8 (every key written through the API is).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The key in base64, only if it is not UTF-8.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_base64: Option<String>,
    /// The value in base64 (standard alphabet, with padding); left out with `values=false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Timestamp of the version returned, in `wall_ms.logical.node` form.
    pub timestamp: String,
}

/// Response to `GET /v1/scan`: one page, and the cursor of the next one (`null` at the end of
/// the ring).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanResponse {
    pub records: Vec<ScanRecord>,
    pub next: Option<String>,
}

/// Records per scan page when `limit` is not given, and the largest `limit` accepted.
pub const DEFAULT_SCAN_LIMIT: usize = 1_000;
pub const MAX_SCAN_LIMIT: usize = 10_000;

/// Largest body `POST /v1/admin/load` accepts.
pub const MAX_LOAD_BYTES: usize = 16 * 1024 * 1024;

/// Whether `name` can name a snapshot: 1 to 64 characters from `A-Z a-z 0-9 . _ -`, not
/// starting with a dot (so it is never `.`, `..` or a hidden file).
pub fn valid_snapshot_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}
