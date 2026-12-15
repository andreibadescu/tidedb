//! Messages of the internal node-to-node API. Encoded with postcard (compact binary).
//!
//! Postcard writes fields one after the other with no names, so a field added in the middle of
//! a message would make it unreadable for older nodes. Fields added after version 0.2 therefore
//! go at the end of a message, as a [`Trailing`]: a 0.2 node stops reading before them, and a
//! message from a 0.2 node ends before them.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tidedb_types::{Record, TokenRange};

use crate::membership::MemberState;
use crate::ring::{Location, Replication};

pub const GOSSIP: &str = "/internal/v1/gossip";
pub const JOIN: &str = "/internal/v1/join";
pub const WRITE: &str = "/internal/v1/write";
pub const READ: &str = "/internal/v1/read";
pub const MERKLE: &str = "/internal/v1/merkle";
pub const FETCH: &str = "/internal/v1/fetch";
pub const SCAN: &str = "/internal/v1/scan";

/// A field added at the end of a message after version 0.2. Postcard's `from_bytes` does not
/// require the input to end after the fields it knows, so a 0.2 node ignores it; a message from
/// a 0.2 node ends before it, which reads as [`Trailing::Missing`]. A field that is there but
/// cannot be decoded reads as [`Trailing::Unreadable`] and is logged at debug level; the rest
/// of the message stays usable. Only the last field of a message may be `Trailing`, so a
/// decoding error kept here cannot hide a later field.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Trailing<T> {
    Present(T),
    /// The message ended before the field: the sender is a 0.2 node.
    #[default]
    Missing,
    Unreadable,
}

impl<T> Trailing<T> {
    pub fn value(self) -> Option<T> {
        match self {
            Trailing::Present(v) => Some(v),
            Trailing::Missing | Trailing::Unreadable => None,
        }
    }

    pub fn is_missing(&self) -> bool {
        matches!(self, Trailing::Missing)
    }
}

impl<T: Serialize> Serialize for Trailing<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Trailing::Present(v) => v.serialize(serializer),
            // Writes nothing, like a 0.2 node.
            Trailing::Missing | Trailing::Unreadable => serializer.serialize_unit(),
        }
    }
}

/// True if `error` is postcard's "the input ended" error, the one a message from a 0.2 node
/// gives when its added field is read.
fn is_end_of_input(error: &str) -> bool {
    error == postcard::Error::DeserializeUnexpectedEnd.to_string()
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Trailing<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match T::deserialize(deserializer) {
            Ok(v) => Ok(Trailing::Present(v)),
            Err(e) if is_end_of_input(&e.to_string()) => Ok(Trailing::Missing),
            Err(e) => {
                tracing::debug!(error = %e, "ignoring a field at the end of a message that could not be decoded");
                Ok(Trailing::Unreadable)
            }
        }
    }
}

/// The locations of `members`, in order, to send after them.
fn locations_of(members: &[MemberState]) -> Trailing<Vec<Location>> {
    Trailing::Present(members.iter().map(|m| m.location.clone()).collect())
}

/// Puts the received locations back into the members they belong to. A list of another length
/// (or none, from a 0.2 node) leaves every location empty, which membership reads as "unknown".
fn with_locations(
    mut members: Vec<MemberState>,
    locations: Trailing<Vec<Location>>,
) -> Vec<MemberState> {
    if let Some(locations) = locations.value()
        && locations.len() == members.len()
    {
        for (m, l) in members.iter_mut().zip(locations) {
            m.location = l;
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
    /// `locations[i]` is the zone and region of `members[i]` (added after 0.2).
    pub locations: Trailing<Vec<Location>>,
}

impl GossipMsg {
    pub fn new(cluster: String, members: Vec<MemberState>) -> Self {
        let locations = locations_of(&members);
        GossipMsg {
            cluster,
            members,
            locations,
        }
    }

    /// True if the sender is a 0.2 node, which knows neither zones nor regions.
    pub fn from_0_2(&self) -> bool {
        self.locations.is_missing()
    }

    /// The members with their locations.
    pub fn into_members(self) -> Vec<MemberState> {
        with_locations(self.members, self.locations)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GossipReply {
    pub members: Vec<MemberState>,
    /// `locations[i]` is the zone and region of `members[i]` (added after 0.2).
    pub locations: Trailing<Vec<Location>>,
}

impl GossipReply {
    pub fn new(members: Vec<MemberState>) -> Self {
        let locations = locations_of(&members);
        GossipReply { members, locations }
    }

    /// True if the sender is a 0.2 node.
    pub fn from_0_2(&self) -> bool {
        self.locations.is_missing()
    }

    /// The members with their locations.
    pub fn into_members(self) -> Vec<MemberState> {
        with_locations(self.members, self.locations)
    }
}

/// What a join request carries after the 0.2 fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinExtra {
    /// The joining member's zone and region.
    pub location: Location,
    /// The joining node's replication setting in its canonical text form (`3`, `eu=2,us=1`).
    pub replication: String,
}

/// Sent by a starting node to a seed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinRequest {
    pub cluster: String,
    /// The replication factor as 0.2 nodes read it: the number, or 0 for a list of regions.
    pub replication_factor: usize,
    pub vnodes: usize,
    pub member: MemberState,
    /// Added after 0.2.
    pub extra: Trailing<JoinExtra>,
}

impl JoinRequest {
    pub fn new(
        cluster: String,
        replication: &Replication,
        vnodes: usize,
        member: MemberState,
    ) -> Self {
        let extra = Trailing::Present(JoinExtra {
            location: member.location.clone(),
            replication: replication.to_string(),
        });
        JoinRequest {
            cluster,
            replication_factor: replication.legacy_factor(),
            vnodes,
            member,
            extra,
        }
    }

    /// True if the sender is a 0.2 node.
    pub fn from_0_2(&self) -> bool {
        self.extra.is_missing()
    }

    /// The joining node's replication setting as text: its own from a newer node, the number
    /// from a 0.2 node.
    pub fn replication(&self) -> String {
        match &self.extra {
            Trailing::Present(extra) => extra.replication.clone(),
            Trailing::Missing | Trailing::Unreadable => self.replication_factor.to_string(),
        }
    }

    /// The joining member with its location.
    pub fn member(&self) -> MemberState {
        let location = match &self.extra {
            Trailing::Present(extra) => extra.location.clone(),
            Trailing::Missing | Trailing::Unreadable => Location::default(),
        };
        MemberState {
            location,
            ..self.member.clone()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum JoinReply {
    Accepted {
        members: Vec<MemberState>,
        /// `locations[i]` is the zone and region of `members[i]` (added after 0.2).
        locations: Trailing<Vec<Location>>,
    },
    Refused {
        reason: String,
    },
}

impl JoinReply {
    pub fn accepted(members: Vec<MemberState>) -> Self {
        let locations = locations_of(&members);
        JoinReply::Accepted { members, locations }
    }

    /// True if the reply accepts the join and comes from a 0.2 node.
    pub fn from_0_2(&self) -> bool {
        matches!(self, JoinReply::Accepted { locations, .. } if locations.is_missing())
    }

    /// The members of an accepted join with their locations (none for a refusal).
    pub fn into_members(self) -> Vec<MemberState> {
        match self {
            JoinReply::Accepted { members, locations } => with_locations(members, locations),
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

    fn member(id: u128, region: &str, zone: &str, status: Status) -> MemberState {
        MemberState {
            id: Uuid::from_u128(id),
            peer_addr: format!("10.0.0.{id}:7071"),
            client_addr: format!("10.0.0.{id}:7070"),
            generation: 3,
            version: 40 + id as u64,
            status,
            tokens: vec![id as u64, 1 << 63, u64::MAX - id as u64],
            left_at_ms: 0,
            location: Location::new(region, zone),
        }
    }

    fn members() -> Vec<MemberState> {
        vec![
            member(1, "eu-west", "eu-west-1a", Status::Up),
            member(2, "", "", Status::Joining),
            member(3, "us-east", "", Status::Leaving),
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

    fn without_locations(members: &[MemberState]) -> Vec<MemberState> {
        members
            .iter()
            .map(|m| MemberState {
                location: Location::default(),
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
        assert!(!back.from_0_2());
        assert_eq!(back.into_members(), ms);

        let bytes = postcard::to_allocvec(&GossipReply::new(ms.clone())).unwrap();
        let read: v0_2::GossipReply = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(read.members, olds);
        let back: GossipReply = postcard::from_bytes(&bytes).unwrap();
        assert!(!back.from_0_2());
        assert_eq!(back.into_members(), ms);

        for (replication, legacy) in [("3", 3), ("eu-west=2,us-east=1", 0)] {
            let replication: Replication = replication.parse().unwrap();
            let req = JoinRequest::new("prod".into(), &replication, 128, ms[0].clone());
            let bytes = postcard::to_allocvec(&req).unwrap();
            let read: v0_2::JoinRequest = postcard::from_bytes(&bytes).unwrap();
            assert_eq!(
                (read.cluster.as_str(), read.replication_factor, read.vnodes),
                ("prod", legacy, 128)
            );
            assert_eq!(read.member, olds[0]);
            let back: JoinRequest = postcard::from_bytes(&bytes).unwrap();
            assert!(!back.from_0_2());
            assert_eq!(back.member(), ms[0]);
            assert_eq!(back.replication(), replication.to_string());
        }

        let bytes = postcard::to_allocvec(&JoinReply::accepted(ms.clone())).unwrap();
        match postcard::from_bytes::<v0_2::JoinReply>(&bytes).unwrap() {
            v0_2::JoinReply::Accepted { members } => assert_eq!(members, olds),
            other => panic!("{other:?}"),
        }
        let back: JoinReply = postcard::from_bytes(&bytes).unwrap();
        assert!(!back.from_0_2());
        assert_eq!(back.into_members(), ms);
        let refused = JoinReply::Refused {
            reason: "no".into(),
        };
        let bytes = postcard::to_allocvec(&refused).unwrap();
        assert!(matches!(
            postcard::from_bytes::<v0_2::JoinReply>(&bytes).unwrap(),
            v0_2::JoinReply::Refused { reason } if reason == "no"
        ));
        assert!(
            !postcard::from_bytes::<JoinReply>(&bytes)
                .unwrap()
                .from_0_2()
        );
    }

    #[test]
    fn messages_from_0_2_nodes_read_without_locations() {
        let ms = members();
        let olds: Vec<v0_2::MemberState> = ms.iter().map(old).collect();
        let plain = without_locations(&ms);

        let bytes = postcard::to_allocvec(&v0_2::GossipMsg {
            cluster: "prod".into(),
            members: olds.clone(),
        })
        .unwrap();
        let msg: GossipMsg = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(msg.cluster, "prod");
        assert!(msg.from_0_2());
        assert_eq!(msg.into_members(), plain);

        let bytes = postcard::to_allocvec(&v0_2::GossipReply {
            members: olds.clone(),
        })
        .unwrap();
        let reply: GossipReply = postcard::from_bytes(&bytes).unwrap();
        assert!(reply.from_0_2());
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
        assert!(req.from_0_2());
        assert_eq!(req.replication(), "3");
        assert_eq!(req.member(), plain[0]);

        let bytes = postcard::to_allocvec(&v0_2::JoinReply::Accepted {
            members: olds.clone(),
        })
        .unwrap();
        let reply: JoinReply = postcard::from_bytes(&bytes).unwrap();
        assert!(reply.from_0_2());
        assert_eq!(reply.into_members(), plain);
    }

    #[test]
    fn a_location_list_of_the_wrong_length_is_ignored() {
        let ms = members();
        let mut msg = GossipMsg::new("prod".into(), ms.clone());
        if let Trailing::Present(list) = &mut msg.locations {
            list.pop();
        }
        let bytes = postcard::to_allocvec(&msg).unwrap();
        let back: GossipMsg = postcard::from_bytes(&bytes).unwrap();
        assert!(!back.from_0_2());
        assert_eq!(back.into_members(), without_locations(&ms));
    }

    #[test]
    fn an_unreadable_trailing_field_is_not_a_0_2_sender() {
        let ms = members();
        let olds: Vec<v0_2::MemberState> = ms.iter().map(old).collect();
        let head = postcard::to_allocvec(&v0_2::GossipMsg {
            cluster: "prod".into(),
            members: olds,
        })
        .unwrap();
        // A list of one location whose zone is 2 bytes of invalid UTF-8.
        let mut damaged = head.clone();
        damaged.extend_from_slice(&[1, 2, 0xff, 0xfe, 0]);
        let msg: GossipMsg = postcard::from_bytes(&damaged).unwrap();
        assert_eq!(msg.locations, Trailing::Unreadable);
        assert!(!msg.from_0_2(), "a damaged field is not a 0.2 sender");
        assert_eq!(msg.into_members(), without_locations(&ms));
        // The same message without the field is a 0.2 sender.
        let msg: GossipMsg = postcard::from_bytes(&head).unwrap();
        assert_eq!(msg.locations, Trailing::Missing);
        // The end-of-input error is told apart from the others by its text.
        let end = postcard::from_bytes::<String>(&[]).unwrap_err().to_string();
        let utf8 = postcard::from_bytes::<String>(&[2, 0xff, 0xfe])
            .unwrap_err()
            .to_string();
        assert!(is_end_of_input(&end), "{end}");
        assert!(!is_end_of_input(&utf8), "{utf8}");
    }
}
