//! Cluster membership: who is in the cluster, in which state, and who looks alive.
//!
//! Every node keeps its own view and spreads it by gossip. For each member the entry with the
//! higher `(generation, version)` wins: the generation goes up on each restart, the version
//! on every heartbeat and state change, so newer information always replaces older rumours.
//! Whether a peer is *down* is decided locally (no fresh heartbeat for `failure_timeout`) and
//! never gossiped, so one confused node cannot convince the others that a peer died.
//!
//! A member's location (zone and region) never changes (its identity pins it), so once known
//! it is kept: a newer state that arrives without one (relayed by a 0.2 node, which does not
//! know locations) keeps it, and any state with a location fills in a missing one.
//!
//! Every member owns at least one ring position (`--vnodes` is 1 or more), so a received state
//! without any cannot come from a working node and is ignored: merged, it would sit in the view
//! with no part of the ring and be written to `members.json`, which then fails its check at the
//! next start.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::logging::short;
use crate::ring::{Location, Replication, Ring};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Status {
    /// Receiving its share of the data; gets writes but serves no reads yet.
    Joining,
    Up,
    /// Handing its data to the nodes that take over its ranges.
    Leaving,
    /// Gone for good. Remembered for a while so stale gossip cannot bring it back.
    Left,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Joining => "joining",
            Status::Up => "up",
            Status::Leaving => "leaving",
            Status::Left => "left",
        }
    }
}

/// What one node says about one member. This is what gossip carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberState {
    pub id: Uuid,
    pub peer_addr: String,
    pub client_addr: String,
    pub generation: u64,
    pub version: u64,
    pub status: Status,
    pub tokens: Vec<u64>,
    /// Wall-clock time the member was marked left (0 otherwise).
    pub left_at_ms: u64,
    /// The member's zone and region (empty: none or not known yet). Not part of the 0.2 layout:
    /// messages carry it after their other fields (see `protocol::Trailing`).
    #[serde(skip)]
    pub location: Location,
}

impl MemberState {
    fn newer_than(&self, other: &MemberState) -> bool {
        (self.generation, self.version) > (other.generation, other.version)
    }
}

struct Entry {
    state: MemberState,
    last_change: Instant,
    alive: bool,
}

/// The rings before and after a membership change.
#[derive(Clone)]
pub struct RingChange {
    pub old: Arc<Ring>,
    pub new: Arc<Ring>,
}

#[derive(Default)]
pub struct MergeOutcome {
    pub ring_change: Option<RingChange>,
    /// Someone marked this node as left (it was removed from the cluster).
    pub removed_me: bool,
}

/// A member as seen by this node.
#[derive(Debug, Clone)]
pub struct MemberView {
    pub state: MemberState,
    pub alive: bool,
}

impl MemberView {
    /// `joining`, `up`, `down`, `leaving` or `left`.
    pub fn status_str(&self) -> &'static str {
        if self.state.status != Status::Left && !self.alive {
            "down"
        } else {
            self.state.status.as_str()
        }
    }
}

struct Rings {
    signature: Vec<(Uuid, Status, Location)>,
    /// Members that own data now (`up`, `leaving`; including down ones).
    current: Arc<Ring>,
    /// Members that will own data once joins and leaves finish (`up`, `joining`).
    future: Arc<Ring>,
}

pub struct Membership {
    me: Uuid,
    replication: Replication,
    failure_timeout: Duration,
    left_retention_ms: u64,
    members: Mutex<HashMap<Uuid, Entry>>,
    rings: RwLock<Rings>,
}

impl Membership {
    pub fn new(
        me: MemberState,
        replication: Replication,
        failure_timeout: Duration,
        left_retention: Duration,
    ) -> Self {
        let id = me.id;
        let mut members = HashMap::new();
        members.insert(
            id,
            Entry {
                state: me,
                last_change: Instant::now(),
                alive: true,
            },
        );
        let m = Membership {
            me: id,
            replication,
            failure_timeout,
            left_retention_ms: left_retention.as_millis() as u64,
            members: Mutex::new(members),
            rings: RwLock::new(Rings {
                signature: Vec::new(),
                current: Arc::default(),
                future: Arc::default(),
            }),
        };
        let members = m.members.lock().unwrap();
        m.rebuild(&members);
        drop(members);
        m
    }

    pub fn id(&self) -> Uuid {
        self.me
    }

    pub fn me(&self) -> MemberState {
        self.members.lock().unwrap()[&self.me].state.clone()
    }

    /// Increments this node's version: the heartbeat others watch for.
    pub fn heartbeat(&self) {
        self.members
            .lock()
            .unwrap()
            .get_mut(&self.me)
            .unwrap()
            .state
            .version += 1;
    }

    /// Changes this node's own status.
    pub fn set_status(&self, status: Status, now_ms: u64) -> Option<RingChange> {
        let mut members = self.members.lock().unwrap();
        let me = &mut members.get_mut(&self.me).unwrap().state;
        if me.status == status {
            return None;
        }
        me.status = status;
        me.version += 1;
        if status == Status::Left {
            me.left_at_ms = now_ms;
        }
        self.rebuild(&members)
    }

    /// Merges a received view into ours.
    pub fn merge(&self, incoming: Vec<MemberState>) -> MergeOutcome {
        let mut out = MergeOutcome::default();
        let mut members = self.members.lock().unwrap();
        let now = Instant::now();
        for mut state in incoming {
            if state.tokens.is_empty() {
                tracing::debug!(
                    peer = short(&state.id.to_string()),
                    "ignoring a member state without ring positions"
                );
                continue;
            }
            if state.id == self.me {
                let me = &members[&self.me].state;
                if state.status == Status::Left && state.newer_than(me) && me.status != Status::Left
                {
                    out.removed_me = true;
                }
                continue;
            }
            match members.get_mut(&state.id) {
                // A member that left stays gone, even if old gossip or a restarted process says otherwise.
                Some(e) if e.state.status == Status::Left && state.status != Status::Left => {}
                Some(e) if state.newer_than(&e.state) => {
                    if state.location.is_empty() {
                        state.location = e.state.location.clone();
                    }
                    if e.state.peer_addr != state.peer_addr {
                        tracing::info!(peer = short(&state.id.to_string()), old = %e.state.peer_addr, new = %state.peer_addr, "peer address changed");
                    }
                    if e.state.status != state.status {
                        tracing::info!(
                            peer = short(&state.id.to_string()),
                            status = state.status.as_str(),
                            "peer status changed"
                        );
                    }
                    if !e.alive {
                        tracing::info!(peer = short(&state.id.to_string()), addr = %state.peer_addr, "peer is up");
                    }
                    e.state = state;
                    e.last_change = now;
                    e.alive = true;
                }
                Some(e) => {
                    if e.state.location.is_empty() && !state.location.is_empty() {
                        e.state.location = state.location;
                    }
                }
                None => {
                    tracing::info!(
                        peer = short(&state.id.to_string()),
                        addr = %state.peer_addr,
                        status = state.status.as_str(),
                        "discovered cluster member"
                    );
                    members.insert(
                        state.id,
                        Entry {
                            state,
                            last_change: now,
                            alive: true,
                        },
                    );
                }
            }
        }
        out.ring_change = self.rebuild(&members);
        out
    }

    /// Marks another member as left on its behalf (it is dead and will not return).
    pub fn mark_left(&self, id: Uuid, now_ms: u64) -> Result<Option<RingChange>, String> {
        if id == self.me {
            return Err("a node cannot remove itself; use decommission".into());
        }
        let mut members = self.members.lock().unwrap();
        let e = members
            .get_mut(&id)
            .ok_or_else(|| format!("node {id} is not a member of this cluster"))?;
        if e.state.status == Status::Left {
            return Ok(None);
        }
        e.state.status = Status::Left;
        e.state.version += 1;
        e.state.left_at_ms = now_ms;
        e.last_change = Instant::now();
        Ok(self.rebuild(&members))
    }

    /// Updates liveness and forgets members that left long ago. Call once per gossip round.
    pub fn tick(&self, now_ms: u64) {
        let mut members = self.members.lock().unwrap();
        for (id, e) in members.iter_mut() {
            if *id == self.me || e.state.status == Status::Left {
                continue;
            }
            let alive = e.last_change.elapsed() < self.failure_timeout;
            if e.alive && !alive {
                tracing::warn!(peer = short(&id.to_string()), addr = %e.state.peer_addr, "peer is down");
            }
            e.alive = alive;
        }
        let retention = self.left_retention_ms;
        members.retain(|id, e| {
            *id == self.me
                || e.state.status != Status::Left
                || now_ms.saturating_sub(e.state.left_at_ms) < retention
        });
    }

    pub fn snapshot(&self) -> Vec<MemberState> {
        self.members
            .lock()
            .unwrap()
            .values()
            .map(|e| e.state.clone())
            .collect()
    }

    pub fn view(&self) -> Vec<MemberView> {
        let mut v: Vec<MemberView> = self
            .members
            .lock()
            .unwrap()
            .values()
            .map(|e| MemberView {
                state: e.state.clone(),
                alive: e.alive,
            })
            .collect();
        v.sort_by(|a, b| {
            a.state
                .client_addr
                .cmp(&b.state.client_addr)
                .then(a.state.id.cmp(&b.state.id))
        });
        v
    }

    pub fn get(&self, id: Uuid) -> Option<MemberView> {
        self.members.lock().unwrap().get(&id).map(|e| MemberView {
            state: e.state.clone(),
            alive: e.alive,
        })
    }

    pub fn is_alive(&self, id: Uuid) -> bool {
        self.members
            .lock()
            .unwrap()
            .get(&id)
            .is_some_and(|e| e.alive && e.state.status != Status::Left)
    }

    pub fn peer_addr(&self, id: Uuid) -> Option<String> {
        self.members
            .lock()
            .unwrap()
            .get(&id)
            .map(|e| e.state.peer_addr.clone())
    }

    /// Other members that look alive and have not left.
    pub fn live_peers(&self) -> Vec<MemberState> {
        self.peers(true)
    }

    /// Other members that look down (and have not left).
    pub fn down_peers(&self) -> Vec<MemberState> {
        self.peers(false)
    }

    fn peers(&self, alive: bool) -> Vec<MemberState> {
        self.members
            .lock()
            .unwrap()
            .values()
            .filter(|e| e.state.id != self.me && e.state.status != Status::Left && e.alive == alive)
            .map(|e| e.state.clone())
            .collect()
    }

    /// Ring of members that own data now.
    pub fn current_ring(&self) -> Arc<Ring> {
        self.rings.read().unwrap().current.clone()
    }

    /// Ring once in-progress joins and leaves complete.
    pub fn future_ring(&self) -> Arc<Ring> {
        self.rings.read().unwrap().future.clone()
    }

    /// Rebuilds the rings if the set of data-owning members changed.
    fn rebuild(&self, members: &HashMap<Uuid, Entry>) -> Option<RingChange> {
        let mut signature: Vec<(Uuid, Status, Location)> = members
            .values()
            .filter(|e| e.state.status != Status::Left)
            .map(|e| (e.state.id, e.state.status, e.state.location.clone()))
            .collect();
        signature.sort_by_key(|(id, _, _)| *id);
        let mut rings = self.rings.write().unwrap();
        if rings.signature == signature {
            return None;
        }
        let pick = |wanted: &[Status]| {
            Arc::new(Ring::with_locations(
                members
                    .values()
                    .filter(|e| wanted.contains(&e.state.status))
                    .map(|e| (e.state.id, e.state.location.clone(), e.state.tokens.clone())),
                self.replication.clone(),
            ))
        };
        let current = pick(&[Status::Up, Status::Leaving]);
        let future = pick(&[Status::Up, Status::Joining]);
        let old = std::mem::replace(&mut rings.current, current.clone());
        rings.future = future;
        rings.signature = signature;
        tracing::debug!(members = current.nodes().len(), "ring rebuilt");
        Some(RingChange { old, new: current })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(id: u128, generation: u64, version: u64, status: Status) -> MemberState {
        MemberState {
            id: Uuid::from_u128(id),
            peer_addr: format!("127.0.0.1:{}", 7000 + id),
            client_addr: format!("127.0.0.1:{}", 8000 + id),
            generation,
            version,
            status,
            tokens: crate::ring::tokens_for(Uuid::from_u128(id), 8),
            left_at_ms: 0,
            location: Location::default(),
        }
    }

    fn membership() -> Membership {
        Membership::new(
            state(1, 1, 0, Status::Up),
            Replication::Each(3),
            Duration::from_millis(100),
            Duration::from_secs(60),
        )
    }

    #[test]
    fn newer_information_wins() {
        let m = membership();
        m.merge(vec![state(2, 1, 5, Status::Up)]);
        m.merge(vec![state(2, 1, 3, Status::Leaving)]);
        assert_eq!(
            m.get(Uuid::from_u128(2)).unwrap().state.status,
            Status::Up,
            "older version ignored"
        );
        m.merge(vec![state(2, 1, 6, Status::Leaving)]);
        assert_eq!(
            m.get(Uuid::from_u128(2)).unwrap().state.status,
            Status::Leaving
        );
    }

    #[test]
    fn states_without_ring_positions_are_ignored() {
        let m = membership();
        let mut unknown = state(2, 1, 5, Status::Up);
        unknown.tokens.clear();
        m.merge(vec![unknown]);
        assert!(
            m.get(Uuid::from_u128(2)).is_none(),
            "a new member without tokens"
        );

        m.merge(vec![state(3, 1, 5, Status::Up)]);
        let mut newer = state(3, 1, 6, Status::Leaving);
        newer.tokens.clear();
        m.merge(vec![newer]);
        let kept = m.get(Uuid::from_u128(3)).unwrap().state;
        assert_eq!(
            (kept.version, kept.status, kept.tokens.is_empty()),
            (5, Status::Up, false),
            "a newer state without tokens"
        );
    }

    #[test]
    fn restart_generation_beats_stale_entries() {
        let m = membership();
        m.merge(vec![state(2, 1, 900, Status::Up)]);
        let mut restarted = state(2, 2, 0, Status::Up);
        restarted.peer_addr = "127.0.0.1:9999".into();
        m.merge(vec![restarted]);
        assert_eq!(m.peer_addr(Uuid::from_u128(2)).unwrap(), "127.0.0.1:9999");
        m.merge(vec![state(2, 1, 1000, Status::Up)]);
        assert_eq!(
            m.peer_addr(Uuid::from_u128(2)).unwrap(),
            "127.0.0.1:9999",
            "stale generation ignored"
        );
    }

    #[test]
    fn known_locations_are_kept_and_rebuild_the_ring() {
        let m = membership();
        let zoned = |id, version, zone: &str| MemberState {
            location: Location::new(format!("r-{zone}"), zone),
            ..state(id, 1, version, Status::Up)
        };
        // Node 2 first arrives without its zone (from a 0.2 relay), then with it at the same version.
        let first = m.merge(vec![state(2, 1, 5, Status::Up)]);
        assert!(first.ring_change.is_some());
        assert_eq!(m.current_ring().zone_of(Uuid::from_u128(2)), "");
        let learned = m.merge(vec![zoned(2, 5, "b")]);
        assert!(
            learned.ring_change.is_some(),
            "learning a zone rebuilds the ring"
        );
        assert_eq!(m.current_ring().region_of(Uuid::from_u128(2)), "r-b");
        // A newer heartbeat without the zone keeps it, and does not rebuild the ring.
        let newer = m.merge(vec![state(2, 1, 9, Status::Up)]);
        assert!(newer.ring_change.is_none());
        let seen = m.get(Uuid::from_u128(2)).unwrap().state;
        assert_eq!((seen.version, seen.location.zone.as_str()), (9, "b"));
        // A state change carries the zone along.
        m.merge(vec![state(2, 1, 10, Status::Leaving)]);
        assert_eq!(m.current_ring().region_of(Uuid::from_u128(2)), "r-b");
        // An older state never changes a known zone.
        m.merge(vec![zoned(2, 3, "c")]);
        assert_eq!(
            m.get(Uuid::from_u128(2)).unwrap().state.location,
            Location::new("r-b", "b")
        );
        // New members arrive with their zone, and the snapshot gossips it on.
        m.merge(vec![zoned(3, 1, "c")]);
        let snapshot = m.snapshot();
        let three = snapshot
            .iter()
            .find(|s| s.id == Uuid::from_u128(3))
            .unwrap();
        assert_eq!(three.location, Location::new("r-c", "c"));
        assert_eq!(m.future_ring().zone_of(Uuid::from_u128(3)), "c");
        assert_eq!(m.future_ring().region_of(Uuid::from_u128(3)), "r-c");
    }

    #[test]
    fn left_members_are_not_revived_by_stale_gossip() {
        let m = membership();
        m.merge(vec![state(2, 1, 5, Status::Up)]);
        m.mark_left(Uuid::from_u128(2), 1_000).unwrap();
        m.merge(vec![state(2, 1, 7, Status::Up), state(2, 2, 0, Status::Up)]);
        assert_eq!(
            m.get(Uuid::from_u128(2)).unwrap().state.status,
            Status::Left
        );
        assert!(!m.current_ring().contains(Uuid::from_u128(2)));
    }

    #[test]
    fn learning_about_own_removal_is_reported() {
        let m = membership();
        let mut removed = state(1, 1, 10, Status::Left);
        removed.left_at_ms = 5;
        assert!(m.merge(vec![removed]).removed_me);
        assert!(!m.merge(vec![state(1, 1, 20, Status::Up)]).removed_me);
    }

    #[test]
    fn down_is_local_and_keeps_ring_positions() {
        let m = membership();
        m.merge(vec![state(2, 1, 1, Status::Up)]);
        assert!(m.is_alive(Uuid::from_u128(2)));
        std::thread::sleep(Duration::from_millis(150));
        m.tick(0);
        assert!(!m.is_alive(Uuid::from_u128(2)));
        assert!(
            m.current_ring().contains(Uuid::from_u128(2)),
            "down members keep their ring positions"
        );
        m.merge(vec![state(2, 1, 2, Status::Up)]);
        assert!(
            m.is_alive(Uuid::from_u128(2)),
            "a fresh heartbeat marks the peer up again"
        );
    }

    #[test]
    fn joining_and_leaving_members_are_pending() {
        let m = membership();
        let change = m.merge(vec![
            state(2, 1, 1, Status::Joining),
            state(3, 1, 1, Status::Leaving),
        ]);
        assert!(change.ring_change.is_some());
        let (current, future) = (m.current_ring(), m.future_ring());
        assert!(!current.contains(Uuid::from_u128(2)) && future.contains(Uuid::from_u128(2)));
        assert!(current.contains(Uuid::from_u128(3)) && !future.contains(Uuid::from_u128(3)));
    }

    #[test]
    fn left_entries_expire_after_retention() {
        let m = membership();
        m.merge(vec![state(2, 1, 1, Status::Up)]);
        m.mark_left(Uuid::from_u128(2), 1_000).unwrap();
        m.tick(1_000 + 59_000);
        assert!(m.get(Uuid::from_u128(2)).is_some());
        m.tick(1_000 + 61_000);
        assert!(m.get(Uuid::from_u128(2)).is_none());
    }
}
