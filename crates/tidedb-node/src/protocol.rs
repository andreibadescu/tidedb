//! Messages of the internal node-to-node API. Encoded with postcard (compact binary).
//!
//! Postcard writes fields one after the other with no names, so a field added in the middle of
//! a message would make it unreadable for older nodes. Fields added after version 0.2 therefore
//! go at the end of a message, as a [`Trailing`]: a 0.2 node stops reading before them, and a
//! message from a 0.2 node ends before them.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tidedb_types::{Record, TokenRange};

use crate::membership::MemberState;

pub const GOSSIP: &str = "/internal/v1/gossip";
pub const JOIN: &str = "/internal/v1/join";
pub const WRITE: &str = "/internal/v1/write";
pub const READ: &str = "/internal/v1/read";
pub const MERKLE: &str = "/internal/v1/merkle";
pub const FETCH: &str = "/internal/v1/fetch";
pub const SCAN: &str = "/internal/v1/scan";

/// A field added at the end of a message after version 0.2. Postcard's `from_bytes` does not
/// require the input to end after the fields it knows, so a 0.2 node ignores it; a message from
/// a 0.2 node ends before it, which reads as `T::default()`. Only the last field of a message
/// may be `Trailing`, so a decoding error swallowed here cannot hide a later field.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Trailing<T>(pub T);

impl<T: Serialize> Serialize for Trailing<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de, T: Deserialize<'de> + Default> Deserialize<'de> for Trailing<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Trailing(T::deserialize(deserializer).unwrap_or_default()))
    }
}

/// The zones of `members`, in order, to send after them.
fn zones_of(members: &[MemberState]) -> Trailing<Vec<String>> {
    Trailing(members.iter().map(|m| m.zone.clone()).collect())
}

/// Puts the received zones back into the members they belong to. A list of another length
/// (or none, from a 0.2 node) leaves every zone empty, which membership reads as "unknown".
fn with_zones(mut members: Vec<MemberState>, zones: Trailing<Vec<String>>) -> Vec<MemberState> {
    if zones.0.len() == members.len() {
        for (m, z) in members.iter_mut().zip(zones.0) {
            m.zone = z;
        }
    }
    members
}

/// One gossip round: the sender's full view. The reply carries the receiver's view
/// ("push-pull"), so both sides learn from one exchange.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GossipMsg {
    pub cluster: String,
    pub members: Vec<MemberState>,
    /// `zones[i]` is the zone of `members[i]` (added after 0.2).
    pub zones: Trailing<Vec<String>>,
}

impl GossipMsg {
    pub fn new(cluster: String, members: Vec<MemberState>) -> Self {
        let zones = zones_of(&members);
        GossipMsg {
            cluster,
            members,
            zones,
        }
    }

    /// The members with their zones.
    pub fn into_members(self) -> Vec<MemberState> {
        with_zones(self.members, self.zones)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GossipReply {
    pub members: Vec<MemberState>,
    /// `zones[i]` is the zone of `members[i]` (added after 0.2).
    pub zones: Trailing<Vec<String>>,
}

impl GossipReply {
    pub fn new(members: Vec<MemberState>) -> Self {
        let zones = zones_of(&members);
        GossipReply { members, zones }
    }

    /// The members with their zones.
    pub fn into_members(self) -> Vec<MemberState> {
        with_zones(self.members, self.zones)
    }
}

/// Sent by a starting node to a seed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinRequest {
    pub cluster: String,
    pub replication_factor: usize,
    pub vnodes: usize,
    pub member: MemberState,
    /// The zone of `member` (added after 0.2).
    pub zone: Trailing<String>,
}

impl JoinRequest {
    pub fn new(
        cluster: String,
        replication_factor: usize,
        vnodes: usize,
        member: MemberState,
    ) -> Self {
        let zone = Trailing(member.zone.clone());
        JoinRequest {
            cluster,
            replication_factor,
            vnodes,
            member,
            zone,
        }
    }

    /// The joining member with its zone.
    pub fn member(&self) -> MemberState {
        MemberState {
            zone: self.zone.0.clone(),
            ..self.member.clone()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum JoinReply {
    Accepted {
        members: Vec<MemberState>,
        /// `zones[i]` is the zone of `members[i]` (added after 0.2).
        zones: Trailing<Vec<String>>,
    },
    Refused {
        reason: String,
    },
}

impl JoinReply {
    pub fn accepted(members: Vec<MemberState>) -> Self {
        let zones = zones_of(&members);
        JoinReply::Accepted { members, zones }
    }

    /// The members of an accepted join with their zones (none for a refusal).
    pub fn into_members(self) -> Vec<MemberState> {
        match self {
            JoinReply::Accepted { members, zones } => with_zones(members, zones),
            JoinReply::Refused { .. } => Vec::new(),
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::membership::Status;
    use uuid::Uuid;

    /// The message types exactly as version 0.2.0 defines them.
    mod v0_2 {
        use serde::{Deserialize, Serialize};
        use uuid::Uuid;

        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        pub enum Status {
            Joining,
            Up,
            Leaving,
            Left,
        }

        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        pub struct MemberState {
            pub id: Uuid,
            pub peer_addr: String,
            pub client_addr: String,
            pub generation: u64,
            pub version: u64,
            pub status: Status,
            pub tokens: Vec<u64>,
            pub left_at_ms: u64,
        }

        #[derive(Debug, Serialize, Deserialize)]
        pub struct GossipMsg {
            pub cluster: String,
            pub members: Vec<MemberState>,
        }

        #[derive(Debug, Serialize, Deserialize)]
        pub struct GossipReply {
            pub members: Vec<MemberState>,
        }

        #[derive(Debug, Serialize, Deserialize)]
        pub struct JoinRequest {
            pub cluster: String,
            pub replication_factor: usize,
            pub vnodes: usize,
            pub member: MemberState,
        }

        #[derive(Debug, Serialize, Deserialize)]
        pub enum JoinReply {
            Accepted { members: Vec<MemberState> },
            Refused { reason: String },
        }
    }

    fn member(id: u128, zone: &str, status: Status) -> MemberState {
        MemberState {
            id: Uuid::from_u128(id),
            peer_addr: format!("10.0.0.{id}:7071"),
            client_addr: format!("10.0.0.{id}:7070"),
            generation: 3,
            version: 40 + id as u64,
            status,
            tokens: vec![id as u64, 1 << 63, u64::MAX - id as u64],
            left_at_ms: 0,
            zone: zone.into(),
        }
    }

    fn members() -> Vec<MemberState> {
        vec![
            member(1, "eu-west-1a", Status::Up),
            member(2, "", Status::Joining),
            member(3, "eu-west-1c", Status::Leaving),
        ]
    }

    fn old(m: &MemberState) -> v0_2::MemberState {
        let status = match m.status {
            Status::Joining => v0_2::Status::Joining,
            Status::Up => v0_2::Status::Up,
            Status::Leaving => v0_2::Status::Leaving,
            Status::Left => v0_2::Status::Left,
        };
        v0_2::MemberState {
            id: m.id,
            peer_addr: m.peer_addr.clone(),
            client_addr: m.client_addr.clone(),
            generation: m.generation,
            version: m.version,
            status,
            tokens: m.tokens.clone(),
            left_at_ms: m.left_at_ms,
        }
    }

    fn without_zones(members: &[MemberState]) -> Vec<MemberState> {
        members
            .iter()
            .map(|m| MemberState {
                zone: String::new(),
                ..m.clone()
            })
            .collect()
    }

    #[test]
    fn messages_stay_readable_by_0_2_nodes() {
        let ms = members();
        let olds: Vec<v0_2::MemberState> = ms.iter().map(old).collect();

        let bytes = postcard::to_allocvec(&GossipMsg::new("prod".into(), ms.clone())).unwrap();
        let read: v0_2::GossipMsg = postcard::from_bytes(&bytes).unwrap();
        assert_eq!((read.cluster.as_str(), &read.members), ("prod", &olds));
        let back: GossipMsg = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(back.into_members(), ms);

        let bytes = postcard::to_allocvec(&GossipReply::new(ms.clone())).unwrap();
        let read: v0_2::GossipReply = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(read.members, olds);
        let back: GossipReply = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(back.into_members(), ms);

        let req = JoinRequest::new("prod".into(), 3, 128, ms[0].clone());
        let bytes = postcard::to_allocvec(&req).unwrap();
        let read: v0_2::JoinRequest = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(
            (read.cluster.as_str(), read.replication_factor, read.vnodes),
            ("prod", 3, 128)
        );
        assert_eq!(read.member, olds[0]);
        let back: JoinRequest = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(back.member(), ms[0]);

        let bytes = postcard::to_allocvec(&JoinReply::accepted(ms.clone())).unwrap();
        match postcard::from_bytes::<v0_2::JoinReply>(&bytes).unwrap() {
            v0_2::JoinReply::Accepted { members } => assert_eq!(members, olds),
            other => panic!("{other:?}"),
        }
        let back: JoinReply = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(back.into_members(), ms);
        let refused = JoinReply::Refused {
            reason: "no".into(),
        };
        let bytes = postcard::to_allocvec(&refused).unwrap();
        assert!(matches!(
            postcard::from_bytes::<v0_2::JoinReply>(&bytes).unwrap(),
            v0_2::JoinReply::Refused { reason } if reason == "no"
        ));
    }

    #[test]
    fn messages_from_0_2_nodes_read_without_zones() {
        let ms = members();
        let olds: Vec<v0_2::MemberState> = ms.iter().map(old).collect();
        let plain = without_zones(&ms);

        let bytes = postcard::to_allocvec(&v0_2::GossipMsg {
            cluster: "prod".into(),
            members: olds.clone(),
        })
        .unwrap();
        let msg: GossipMsg = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(msg.cluster, "prod");
        assert_eq!(msg.into_members(), plain);

        let bytes = postcard::to_allocvec(&v0_2::GossipReply {
            members: olds.clone(),
        })
        .unwrap();
        let reply: GossipReply = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(reply.into_members(), plain);

        let bytes = postcard::to_allocvec(&v0_2::JoinRequest {
            cluster: "prod".into(),
            replication_factor: 3,
            vnodes: 128,
            member: olds[0].clone(),
        })
        .unwrap();
        let req: JoinRequest = postcard::from_bytes(&bytes).unwrap();
        assert_eq!((req.replication_factor, req.vnodes), (3, 128));
        assert_eq!(req.member(), plain[0]);

        let bytes = postcard::to_allocvec(&v0_2::JoinReply::Accepted {
            members: olds.clone(),
        })
        .unwrap();
        let reply: JoinReply = postcard::from_bytes(&bytes).unwrap();
        assert!(matches!(&reply, JoinReply::Accepted { zones, .. } if zones.0.is_empty()));
        assert_eq!(reply.into_members(), plain);
    }

    #[test]
    fn a_zone_list_of_the_wrong_length_is_ignored() {
        let ms = members();
        let mut msg = GossipMsg::new("prod".into(), ms.clone());
        msg.zones.0.pop();
        let bytes = postcard::to_allocvec(&msg).unwrap();
        let back: GossipMsg = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(back.into_members(), without_zones(&ms));
    }
}
