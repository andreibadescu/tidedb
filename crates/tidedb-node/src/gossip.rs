//! Joining the cluster through seeds, and the gossip loop that keeps membership up to date.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rand::seq::IndexedRandom;
use uuid::Uuid;

use crate::logging::short;
use crate::membership::{MemberState, RingChange, Status};
use crate::node::Node;
use crate::protocol::{GOSSIP, GossipMsg, GossipReply, JOIN, JoinReply, JoinRequest};

/// Lets something through at most once per `every` (a warning that would repeat every round).
pub(crate) struct Throttle {
    every: Duration,
    last: Mutex<Option<Instant>>,
}

impl Throttle {
    pub(crate) fn new(every: Duration) -> Self {
        Throttle {
            every,
            last: Mutex::new(None),
        }
    }

    /// True the first time, then again once `every` has passed since the last `true`.
    pub(crate) fn allow(&self, now: Instant) -> bool {
        let mut last = self.last.lock().unwrap();
        if last.is_some_and(|t| now.duration_since(t) < self.every) {
            return false;
        }
        *last = Some(now);
        true
    }
}

/// Whether a message from a 0.2 node deserves a warning: only while zones or regions are in
/// use (0.2 nodes ignore them and place keys differently), and at most once per throttle period.
pub(crate) fn warn_about_0_2(locations_in_use: bool, throttle: &Throttle, now: Instant) -> bool {
    locations_in_use && throttle.allow(now)
}

impl Node {
    fn other_seeds(&self) -> Vec<String> {
        self.config
            .seeds
            .iter()
            .filter(|s| **s != self.peer_addr)
            .cloned()
            .collect()
    }

    /// A node is its own seed if no seeds are configured or its own address is in the list.
    fn is_own_seed(&self) -> bool {
        self.config.seeds.is_empty() || self.config.seeds.contains(&self.peer_addr)
    }

    /// Handles a gossip message from a peer and returns our view.
    pub fn handle_gossip(self: &Arc<Self>, msg: GossipMsg) -> Result<GossipReply, String> {
        if msg.cluster != self.config.cluster_name {
            return Err(format!(
                "cluster name mismatch: this node is in '{}', the sender in '{}'",
                self.config.cluster_name, msg.cluster
            ));
        }
        self.note_sender(msg.from_0_2());
        self.apply_gossip(msg.into_members());
        Ok(GossipReply::new(self.membership.snapshot()))
    }

    /// Logs a warning (at most once a minute) when a message came from a 0.2 node while this
    /// node or a known member has a zone or a region.
    pub(crate) fn note_sender(&self, from_0_2: bool) {
        if !from_0_2 {
            return;
        }
        let in_use = self
            .membership
            .snapshot()
            .iter()
            .any(|m| !m.location.is_empty());
        if warn_about_0_2(in_use, &self.old_peer_warning, Instant::now()) {
            tracing::warn!(
                "a node of version 0.2 is in the cluster: it ignores zones and regions and places keys differently; upgrade every node before using zones or regions"
            );
        }
    }

    /// Handles a join request (this node acts as a seed).
    pub fn handle_join(self: &Arc<Self>, req: JoinRequest) -> JoinReply {
        let refuse = |reason: String| {
            tracing::warn!(node = short(&req.member.id.to_string()), %reason, "refused a node trying to join");
            JoinReply::Refused { reason }
        };
        if req.cluster != self.config.cluster_name {
            return refuse(format!(
                "cluster name mismatch: the cluster is '{}', the joining node has '{}'",
                self.config.cluster_name, req.cluster
            ));
        }
        // Compared as canonical text, which also covers a 0.2 joiner (its number) against a
        // cluster with a list of regions.
        let theirs = req.replication();
        if theirs != self.config.replication_factor.to_string() {
            return refuse(format!(
                "replication factor mismatch: the cluster uses {}, the joining node has {theirs}",
                self.config.replication_factor
            ));
        }
        self.note_sender(req.from_0_2());
        if req.vnodes != self.config.vnodes {
            return refuse(format!(
                "vnodes mismatch: the cluster uses {}, the joining node has {}",
                self.config.vnodes, req.vnodes
            ));
        }
        if self
            .membership
            .get(req.member.id)
            .is_some_and(|m| m.state.status == Status::Left)
        {
            return refuse(format!(
                "node {} was removed from the cluster; wipe its data directory to rejoin as a new node",
                req.member.id
            ));
        }
        self.apply_gossip(vec![req.member()]);
        JoinReply::accepted(self.membership.snapshot())
    }

    fn apply_gossip(self: &Arc<Self>, members: Vec<MemberState>) {
        let outcome = self.membership.merge(members);
        if outcome.removed_me {
            self.on_removed();
        }
        if let Some(change) = outcome.ring_change {
            self.on_ring_change(change);
        }
    }

    /// Another node marked this one as removed. It stops serving and asks its process to exit.
    pub(crate) fn on_removed(self: &Arc<Self>) {
        tracing::error!("this node was removed from the cluster by an operator; stopping");
        self.request_exit();
    }

    /// Called whenever the set of data-owning members changes.
    pub(crate) fn on_ring_change(self: &Arc<Self>, change: RingChange) {
        tracing::info!(
            before = change.old.nodes().len(),
            after = change.new.nodes().len(),
            "ring changed"
        );
        self.after_ring_change(change);
    }

    /// One gossip round: send our view to a random live peer, sometimes to a down peer (to
    /// notice recovery) and sometimes to a seed (to heal partitions), and merge the replies.
    async fn gossip_round(self: &Arc<Self>) {
        self.membership.heartbeat();
        self.metrics.gossip_rounds.inc();
        let live = self.membership.live_peers();
        let down = self.membership.down_peers();
        let mut targets: Vec<String> = Vec::new();
        {
            let mut rng = rand::rng();
            if let Some(p) = live.choose(&mut rng) {
                targets.push(p.peer_addr.clone());
            }
            if !down.is_empty() && rand::random_bool(down.len() as f64 / (live.len() + 1) as f64) {
                targets.extend(down.choose(&mut rng).map(|p| p.peer_addr.clone()));
            }
            let seeds = self.other_seeds();
            if !seeds.is_empty()
                && (live.is_empty() || rand::random_bool(1.0 / (live.len() + 1) as f64))
            {
                targets.extend(seeds.choose(&mut rng).cloned());
            }
        }
        targets.sort();
        targets.dedup();
        let msg = GossipMsg::new(self.config.cluster_name.clone(), self.membership.snapshot());
        let timeout = self.config.request_timeout().min(Duration::from_secs(1));
        let calls = targets.iter().map(|addr| {
            self.transport
                .call::<_, GossipReply>(addr, GOSSIP, &msg, timeout)
        });
        for (addr, reply) in targets.iter().zip(futures::future::join_all(calls).await) {
            match reply {
                Ok(reply) => {
                    self.note_sender(reply.from_0_2());
                    self.apply_gossip(reply.into_members())
                }
                Err(e) => tracing::debug!(peer = %addr, error = %e, "gossip failed"),
            }
        }
        self.membership.tick(self.hlc.wall_ms());
        self.save_known_members();
    }

    pub(crate) fn start_gossip(self: &Arc<Self>) {
        self.spawn_loop("gossip", |node| async move {
            let mut every = tokio::time::interval(node.config.gossip_interval());
            every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                every.tick().await;
                node.gossip_round().await;
            }
        });
    }

    /// Adds the members stored in `members.json` (the view from before a restart) to this
    /// node's view, like gossip from an older source.
    fn load_known_members(self: &Arc<Self>) {
        match crate::known_members::load(&self.data_dir) {
            Ok(members) => {
                let others: Vec<MemberState> =
                    members.into_iter().filter(|m| m.id != self.id).collect();
                if !others.is_empty() {
                    tracing::info!(
                        members = others.len(),
                        "loaded the members known before this start"
                    );
                    self.apply_gossip(others);
                }
            }
            Err(e) => tracing::warn!(error = %e, "ignoring the stored members"),
        }
    }

    /// Writes `members.json` if the known members changed since it was last written.
    pub(crate) fn save_known_members(&self) {
        let members = self.membership.snapshot();
        let fingerprint = crate::known_members::fingerprint(&members);
        let mut saved = self.members_saved.lock().unwrap();
        if *saved == fingerprint {
            return;
        }
        match crate::known_members::save(&self.data_dir, &members, !self.config.unsafe_no_fsync) {
            Ok(()) => *saved = fingerprint,
            Err(e) => tracing::warn!(error = %e, "cannot save the known members"),
        }
    }

    /// Joins the cluster: contacts the seeds until one accepts, receives the current
    /// membership, takes over data if this is a new node, and marks itself up.
    pub(crate) async fn join(self: &Arc<Self>) -> anyhow::Result<()> {
        // A restarted node starts from the members it knew, so a seed with no other seed to
        // ask does not serve requests with a ring of itself alone.
        self.load_known_members();
        let seeds = self.other_seeds();
        let retry = self
            .config
            .gossip_interval()
            .clamp(Duration::from_millis(100), Duration::from_secs(1));
        let mut attempts = 0u64;
        let joined_via = loop {
            let req = JoinRequest::new(
                self.config.cluster_name.clone(),
                &self.config.replication_factor,
                self.config.vnodes,
                self.membership.me(),
            );
            let mut accepted = None;
            for seed in &seeds {
                match self
                    .transport
                    .call::<_, JoinReply>(seed, JOIN, &req, self.config.request_timeout())
                    .await
                {
                    Ok(reply @ JoinReply::Accepted { .. }) => {
                        self.note_sender(reply.from_0_2());
                        self.apply_gossip(reply.into_members());
                        accepted = Some(seed.clone());
                        break;
                    }
                    Ok(JoinReply::Refused { reason }) => {
                        anyhow::bail!("seed {seed} refused this node: {reason}")
                    }
                    Err(e) => tracing::debug!(%seed, error = %e, "seed is not reachable"),
                }
            }
            if let Some(seed) = accepted {
                break Some(seed);
            }
            if self.is_own_seed() && (seeds.is_empty() || attempts == 0) {
                break None;
            }
            if attempts.is_multiple_of(10) {
                tracing::info!(seeds = ?seeds, "waiting for a seed node to answer");
            }
            attempts += 1;
            tokio::time::sleep(retry).await;
        };
        self.start_gossip();
        match &joined_via {
            Some(seed) => {
                tracing::info!(%seed, members = self.membership.snapshot().len(), "joined the cluster")
            }
            None if self.identity().bootstrapped => {
                tracing::info!("no other seed answered; continuing with the members known so far")
            }
            None => {
                tracing::info!("no other seed answered; starting as the first node of the cluster")
            }
        }
        let first_node = joined_via.is_none();
        if !self.identity().bootstrapped && !first_node {
            self.membership
                .set_status(Status::Joining, self.hlc.wall_ms());
            self.bootstrap().await?;
        }
        if let Some(change) = self.membership.set_status(Status::Up, self.hlc.wall_ms()) {
            self.on_ring_change(change);
        }
        self.update_identity(|id| id.bootstrapped = true);
        self.save_known_members();
        Ok(())
    }

    /// Short ID of a member, for logs.
    pub fn short_id(id: Uuid) -> String {
        short(&id.to_string()).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warning_about_0_2_nodes_needs_locations_and_waits_a_minute() {
        let start = Instant::now();
        let quiet = Throttle::new(Duration::from_secs(60));
        assert!(
            !warn_about_0_2(false, &quiet, start),
            "no zones or regions: no warning"
        );
        assert!(!warn_about_0_2(
            false,
            &quiet,
            start + Duration::from_secs(1)
        ));
        let throttle = Throttle::new(Duration::from_secs(60));
        assert!(warn_about_0_2(true, &throttle, start));
        assert!(
            !warn_about_0_2(true, &throttle, start + Duration::from_secs(30)),
            "twice within a minute"
        );
        assert!(!warn_about_0_2(
            true,
            &throttle,
            start + Duration::from_secs(59)
        ));
        assert!(
            warn_about_0_2(true, &throttle, start + Duration::from_secs(60)),
            "again after a minute"
        );
        assert!(!warn_about_0_2(
            true,
            &throttle,
            start + Duration::from_secs(61)
        ));
    }
}
