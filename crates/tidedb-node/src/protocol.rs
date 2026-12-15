//! Messages of the internal node-to-node API. Encoded with postcard (compact binary).

use serde::{Deserialize, Serialize};
use tidedb_types::{Record, TokenRange};

use crate::membership::MemberState;

pub const GOSSIP: &str = "/internal/v1/gossip";
pub const JOIN: &str = "/internal/v1/join";
pub const WRITE: &str = "/internal/v1/write";
pub const READ: &str = "/internal/v1/read";
pub const MERKLE: &str = "/internal/v1/merkle";
pub const FETCH: &str = "/internal/v1/fetch";
pub const SCAN: &str = "/internal/v1/scan";

/// One gossip round: the sender's full view. The reply carries the receiver's view
/// ("push-pull"), so both sides learn from one exchange.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GossipMsg {
    pub cluster: String,
    pub members: Vec<MemberState>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GossipReply {
    pub members: Vec<MemberState>,
}

/// Sent by a starting node to a seed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinRequest {
    pub cluster: String,
    pub replication_factor: usize,
    pub vnodes: usize,
    pub member: MemberState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum JoinReply {
    Accepted { members: Vec<MemberState> },
    Refused { reason: String },
}

/// Store these records (replication, hints, read repair, repair, streaming).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplicaWrite {
    pub records: Vec<Record>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteAck {
    pub stored: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplicaRead {
    pub key: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadReply {
    pub record: Option<Record>,
}

/// Compare fingerprints of a range. If `root` matches the receiver's, the reply is `InSync`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MerkleRequest {
    pub range: TokenRange,
    pub leaves: u32,
    pub root: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum MerkleReply {
    InSync,
    Leaves(Vec<u64>),
}

/// Fetch the records of some leaves (buckets) of a range.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchRequest {
    pub range: TokenRange,
    pub leaves: u32,
    /// Leaf indices; empty means the whole range.
    pub buckets: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchReply {
    pub records: Vec<Record>,
}

/// One page of the token interval `[lo, hi]` (inclusive, not wrapping) from a replica: the
/// newest local version of each key after the position `(lo, after)` (from the first key of
/// token `lo` without `after`), tombstones included, at most `limit` records and about
/// `max_bytes` of keys and values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplicaScan {
    pub lo: u64,
    pub hi: u64,
    pub after: Option<Vec<u8>>,
    pub limit: u32,
    pub max_bytes: u32,
}

/// `more` is true if the replica holds records of the interval after the last one returned.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanReply {
    pub records: Vec<Record>,
    pub more: bool,
}
