//! Consistent hashing with virtual nodes.
//!
//! Picture the 64-bit hash space as a clock face. Each node places `vnodes` markers (tokens)
//! at pseudo-random positions. A key hashes to a position and belongs to the next N distinct
//! nodes clockwise (N = replication factor). Adding a node only takes over the arcs just
//! before its markers, so only a small share of keys move.
//!
//! With zones (racks, availability zones), the walk first takes only nodes from zones that hold
//! no copy yet, so the N copies land in different zones and losing one zone keeps a majority of
//! every key's copies. Once every zone holds a copy, the walk takes the next nodes not taken
//! yet. Nodes without a zone count as one zone, so a ring without zones places keys as before.

use std::collections::HashMap;

use tidedb_types::TokenRange;
use uuid::Uuid;
use xxhash_rust::xxh3::xxh3_64;

/// The ring positions of a node. Derived from its ID, so they are stable across restarts.
pub fn tokens_for(node: Uuid, vnodes: usize) -> Vec<u64> {
    (0..vnodes as u32)
        .map(|i| {
            let mut buf = [0u8; 20];
            buf[..16].copy_from_slice(node.as_bytes());
            buf[16..].copy_from_slice(&i.to_be_bytes());
            xxh3_64(&buf)
        })
        .collect()
}

/// An immutable snapshot of the ring. Rebuilt whenever membership changes.
#[derive(Debug, Clone, Default)]
pub struct Ring {
    rf: usize,
    nodes: Vec<Uuid>,
    /// Each node's zone, by index into `nodes` (empty: no zone).
    zones: Vec<String>,
    /// Each node's zone as a small number, by index into `nodes`.
    zone_ids: Vec<u32>,
    /// Number of distinct zones (nodes without a zone count as one).
    zone_count: usize,
    /// `(token, index into nodes)`, sorted.
    tokens: Vec<(u64, u32)>,
}

impl Ring {
    /// A ring whose members have no zone.
    pub fn new(members: impl IntoIterator<Item = (Uuid, Vec<u64>)>, rf: usize) -> Self {
        Self::with_zones(
            members
                .into_iter()
                .map(|(id, tokens)| (id, String::new(), tokens)),
            rf,
        )
    }

    /// A ring of `(node, zone, tokens)`; an empty zone means "no zone".
    pub fn with_zones(
        members: impl IntoIterator<Item = (Uuid, String, Vec<u64>)>,
        rf: usize,
    ) -> Self {
        let mut members: Vec<(Uuid, String, Vec<u64>)> = members.into_iter().collect();
        members.sort_by_key(|(id, _, _)| *id);
        members.dedup_by_key(|(id, _, _)| *id);
        let mut tokens = Vec::new();
        for (i, (_, _, ts)) in members.iter().enumerate() {
            tokens.extend(ts.iter().map(|t| (*t, i as u32)));
        }
        // Equal tokens from two nodes are astronomically unlikely; the sort makes even that deterministic.
        tokens.sort_unstable();
        tokens.dedup_by_key(|(t, _)| *t);
        let mut names: Vec<&str> = members.iter().map(|(_, z, _)| z.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        let zone_ids = members
            .iter()
            .map(|(_, z, _)| names.binary_search(&z.as_str()).unwrap() as u32)
            .collect();
        let zone_count = names.len();
        Ring {
            rf,
            zone_ids,
            zone_count,
            zones: members.iter().map(|(_, z, _)| z.clone()).collect(),
            nodes: members.into_iter().map(|(id, _, _)| id).collect(),
            tokens,
        }
    }

    pub fn replication_factor(&self) -> usize {
        self.rf
    }

    pub fn nodes(&self) -> &[Uuid] {
        &self.nodes
    }

    pub fn contains(&self, node: Uuid) -> bool {
        self.nodes.contains(&node)
    }

    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    /// The zone of `node` (empty: no zone, or not a member).
    pub fn zone_of(&self, node: Uuid) -> &str {
        self.nodes
            .binary_search(&node)
            .map_or("", |i| self.zones[i].as_str())
    }

    /// The replicas of `token`, the first being the primary: walking clockwise, first one node
    /// per zone until N nodes or every zone holds a copy, then the next nodes not taken yet.
    /// Without zones these are the first N distinct nodes clockwise.
    pub fn replicas(&self, token: u64) -> Vec<Uuid> {
        if self.tokens.is_empty() {
            return Vec::new();
        }
        let want = self.rf.min(self.nodes.len());
        let start = self.tokens.partition_point(|(t, _)| *t < token);
        let walk = (0..self.tokens.len()).map(|i| self.tokens[(start + i) % self.tokens.len()].1);
        let mut taken: Vec<u32> = Vec::with_capacity(want);
        let mut zones_used: Vec<u32> = Vec::with_capacity(want);
        let zones_wanted = want.min(self.zone_count);
        for idx in walk.clone() {
            let zone = self.zone_ids[idx as usize];
            if !zones_used.contains(&zone) {
                zones_used.push(zone);
                taken.push(idx);
                if zones_used.len() == zones_wanted {
                    break;
                }
            }
        }
        if taken.len() < want {
            for idx in walk {
                if !taken.contains(&idx) {
                    taken.push(idx);
                    if taken.len() == want {
                        break;
                    }
                }
            }
        }
        taken.into_iter().map(|i| self.nodes[i as usize]).collect()
    }

    pub fn replicas_for_key(&self, key: &[u8]) -> Vec<Uuid> {
        self.replicas(tidedb_storage::token(key))
    }

    /// Each node's share of the ring as primary, in percent. Shares add up to 100.
    pub fn primary_shares(&self) -> HashMap<Uuid, f64> {
        let mut out: HashMap<Uuid, f64> = self.nodes.iter().map(|n| (*n, 0.0)).collect();
        if self.nodes.len() == 1 {
            out.insert(self.nodes[0], 100.0);
            return out;
        }
        for (i, (t, idx)) in self.tokens.iter().enumerate() {
            let prev = self.tokens[(i + self.tokens.len() - 1) % self.tokens.len()].0;
            let arc = t.wrapping_sub(prev) as f64;
            *out.get_mut(&self.nodes[*idx as usize]).unwrap() += arc / 2f64.powi(64) * 100.0;
        }
        out
    }

    /// The ring as arcs with their replica lists. Neighbouring arcs with the same replicas
    /// are merged. A single arc covering everything is returned as [`TokenRange::FULL`].
    pub fn ranges(&self) -> Vec<(TokenRange, Vec<Uuid>)> {
        let boundaries: Vec<u64> = self.tokens.iter().map(|(t, _)| *t).collect();
        merge_arcs(&boundaries, |t| self.replicas(t))
    }

    /// Ranges for which `node` is a replica.
    pub fn ranges_of(&self, node: Uuid) -> Vec<(TokenRange, Vec<Uuid>)> {
        self.ranges()
            .into_iter()
            .filter(|(_, r)| r.contains(&node))
            .collect()
    }

    /// Ranges for which `node` is the primary (first) replica.
    pub fn primary_ranges_of(&self, node: Uuid) -> Vec<(TokenRange, Vec<Uuid>)> {
        self.ranges()
            .into_iter()
            .filter(|(_, r)| r.first() == Some(&node))
            .collect()
    }

    /// Ranges `node` replicates in `new` but did not replicate in `old`.
    pub fn gained_ranges(old: &Ring, new: &Ring, node: Uuid) -> Vec<TokenRange> {
        Self::gained_arcs(old, new, node)
            .into_iter()
            .map(|(r, _)| r)
            .collect()
    }

    /// Like [`Ring::gained_ranges`], with the nodes that can supply each range's data: every
    /// other replica of it in either ring.
    pub fn gained_arcs(old: &Ring, new: &Ring, node: Uuid) -> Vec<(TokenRange, Vec<Uuid>)> {
        let mut boundaries: Vec<u64> = old
            .tokens
            .iter()
            .chain(new.tokens.iter())
            .map(|(t, _)| *t)
            .collect();
        boundaries.sort_unstable();
        boundaries.dedup();
        merge_arcs(&boundaries, |t| {
            let now = new.replicas(t);
            if !now.contains(&node) || old.replicas(t).contains(&node) {
                return None;
            }
            let mut sources: Vec<Uuid> = old
                .replicas(t)
                .into_iter()
                .chain(now)
                .filter(|n| *n != node)
                .collect();
            sources.sort();
            sources.dedup();
            Some(sources)
        })
        .into_iter()
        .filter_map(|(r, sources)| sources.map(|s| (r, s)))
        .collect()
    }

    /// True if `token` is in a range `node` replicates.
    pub fn is_replica(&self, node: Uuid, token: u64) -> bool {
        self.replicas(token).contains(&node)
    }
}

/// Splits the ring at `boundaries` (sorted, distinct) into arcs `(prev, b]`, labels each arc by
/// `label(b)`, and merges neighbouring arcs with equal labels, including across the wrap.
fn merge_arcs<L: PartialEq + Clone>(
    boundaries: &[u64],
    label: impl Fn(u64) -> L,
) -> Vec<(TokenRange, L)> {
    if boundaries.is_empty() {
        return Vec::new();
    }
    let n = boundaries.len();
    let arcs: Vec<(u64, u64, L)> = (0..n)
        .map(|i| {
            (
                boundaries[(i + n - 1) % n],
                boundaries[i],
                label(boundaries[i]),
            )
        })
        .collect();
    if arcs.iter().all(|a| a.2 == arcs[0].2) {
        return vec![(TokenRange::FULL, arcs[0].2.clone())];
    }
    let mut merged: Vec<(u64, u64, L)> = Vec::new();
    for (start, end, l) in arcs {
        match merged.last_mut() {
            Some(last) if last.2 == l => last.1 = end,
            _ => merged.push((start, end, l)),
        }
    }
    if merged.len() > 1 && merged[0].2 == merged.last().unwrap().2 {
        let last = merged.pop().unwrap();
        merged[0].0 = last.0;
    }
    merged
        .into_iter()
        .map(|(s, e, l)| (TokenRange::new(s, e), l))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(n: u128, seed: u128) -> Vec<Uuid> {
        (0..n)
            .map(|i| {
                Uuid::from_u128(xxhash_rust::xxh3::xxh3_128(
                    &(seed * 1000 + i).to_le_bytes(),
                ))
            })
            .collect()
    }

    fn ring(nodes: &[Uuid], rf: usize, vnodes: usize) -> Ring {
        Ring::new(nodes.iter().map(|n| (*n, tokens_for(*n, vnodes))), rf)
    }

    fn zoned(nodes: &[Uuid], zones: &[&str], rf: usize, vnodes: usize) -> Ring {
        Ring::with_zones(
            nodes
                .iter()
                .zip(zones)
                .map(|(n, z)| (*n, z.to_string(), tokens_for(*n, vnodes))),
            rf,
        )
    }

    /// The placement before zones: the first `rf` distinct nodes clockwise.
    fn first_distinct(nodes: &[Uuid], rf: usize, vnodes: usize, token: u64) -> Vec<Uuid> {
        let mut all: Vec<(u64, Uuid)> = nodes
            .iter()
            .flat_map(|n| tokens_for(*n, vnodes).into_iter().map(move |t| (t, *n)))
            .collect();
        all.sort_unstable();
        let start = all.partition_point(|(t, _)| *t < token);
        let mut out = Vec::new();
        for i in 0..all.len() {
            let node = all[(start + i) % all.len()].1;
            if !out.contains(&node) && out.len() < rf.min(nodes.len()) {
                out.push(node);
            }
        }
        out
    }

    fn keys(n: usize) -> Vec<Vec<u8>> {
        (0..n)
            .map(|i| format!("random-key-{i}-{}", i.wrapping_mul(2654435761)).into_bytes())
            .collect()
    }

    #[test]
    fn placement_is_deterministic() {
        let nodes = ids(4, 1);
        let a = ring(&nodes, 3, 128);
        let mut reversed = nodes.clone();
        reversed.reverse();
        let b = ring(&reversed, 3, 128);
        for k in keys(1_000) {
            assert_eq!(a.replicas_for_key(&k), b.replicas_for_key(&k));
        }
        assert_eq!(
            a.replicas_for_key(b"order:42"),
            b.replicas_for_key(b"order:42")
        );
    }

    #[test]
    fn replica_lists_hold_distinct_nodes() {
        let r = ring(&ids(5, 2), 3, 128);
        for k in keys(2_000) {
            let reps = r.replicas_for_key(&k);
            assert_eq!(reps.len(), 3);
            assert!(reps[0] != reps[1] && reps[1] != reps[2] && reps[0] != reps[2]);
        }
    }

    #[test]
    fn small_cluster_uses_every_node() {
        let nodes = ids(2, 3);
        let r = ring(&nodes, 3, 128);
        for k in keys(100) {
            let mut reps = r.replicas_for_key(&k);
            reps.sort();
            let mut all = nodes.clone();
            all.sort();
            assert_eq!(reps, all);
        }
        assert!(Ring::default().replicas(5).is_empty());
    }

    #[test]
    fn keys_spread_evenly() {
        let nodes = ids(5, 4);
        let r = ring(&nodes, 3, 128);
        let mut counts: HashMap<Uuid, usize> = HashMap::new();
        for k in keys(100_000) {
            *counts.entry(r.replicas_for_key(&k)[0]).or_default() += 1;
        }
        println!(
            "primary keys per node (100,000 keys, 5 nodes, 128 vnodes): {:?}",
            counts.values().collect::<Vec<_>>()
        );
        assert_eq!(counts.len(), 5);
        for (node, c) in &counts {
            assert!(
                (14_000..=26_000).contains(c),
                "{node} is primary for {c} keys"
            );
        }
        let total: f64 = r.primary_shares().values().sum();
        assert!((total - 100.0).abs() < 1e-6);
    }

    #[test]
    fn ring_shares_stay_within_30_percent_of_average_for_many_clusters() {
        let mut worst: f64 = 0.0;
        for seed in 0..20 {
            for n in [3u128, 5, 10] {
                let r = ring(&ids(n, 100 + seed), 3, 128);
                let avg = 100.0 / n as f64;
                for share in r.primary_shares().values() {
                    worst = worst.max((share - avg).abs() / avg);
                }
            }
        }
        println!(
            "worst deviation from the average ring share over 60 clusters: {:.1}%",
            worst * 100.0
        );
        assert!(worst < 0.30, "worst deviation {worst}");
    }

    #[test]
    fn adding_a_node_moves_only_keys_it_takes_over() {
        let nodes = ids(5, 5);
        let before = ring(&nodes[..4], 3, 128);
        let after = ring(&nodes, 3, 128);
        let new = nodes[4];
        let mut changed = 0;
        let ks = keys(20_000);
        for k in &ks {
            let (b, a) = (before.replicas_for_key(k), after.replicas_for_key(k));
            if a != b {
                changed += 1;
                assert!(a.contains(&new), "a changed list must include the new node");
            } else {
                assert!(!a.contains(&new));
            }
        }
        let pct = changed as f64 / ks.len() as f64 * 100.0;
        println!(
            "adding a 5th node changed the replica list of {pct:.1}% of keys (ideal: 3/5 = 60%)"
        );
        assert!((45.0..75.0).contains(&pct), "{pct}");
    }

    #[test]
    fn ranges_cover_the_ring_and_match_replicas() {
        let nodes = ids(3, 6);
        let r = ring(&nodes, 2, 16);
        let ranges = r.ranges();
        let total: u128 = ranges.iter().map(|(rg, _)| rg.len()).sum();
        assert_eq!(total, 1u128 << 64);
        for k in keys(2_000) {
            let t = tidedb_storage::token(&k);
            let (_, reps) = ranges.iter().find(|(rg, _)| rg.contains(t)).unwrap();
            assert_eq!(reps, &r.replicas(t));
        }
        let mine: u128 = r
            .primary_ranges_of(nodes[0])
            .iter()
            .map(|(rg, _)| rg.len())
            .sum();
        let share = r.primary_shares()[&nodes[0]];
        assert!(((mine as f64 / 2f64.powi(64) * 100.0) - share).abs() < 1e-6);
    }

    #[test]
    fn copies_land_in_different_zones() {
        let nodes = ids(6, 20);
        let zones = ["a", "a", "b", "b", "c", "c"];
        let r = zoned(&nodes, &zones, 3, 128);
        let plain = ring(&nodes, 3, 128);
        assert_eq!(r.zone_of(nodes[2]), "b");
        assert_eq!(r.zone_of(Uuid::nil()), "");
        let mut held: HashMap<Uuid, usize> = HashMap::new();
        for k in keys(5_000) {
            let reps = r.replicas_for_key(&k);
            let mut zs: Vec<&str> = reps.iter().map(|n| r.zone_of(*n)).collect();
            zs.sort_unstable();
            assert_eq!(zs, ["a", "b", "c"], "{reps:?}");
            assert_eq!(reps[0], plain.replicas_for_key(&k)[0], "the primary moved");
            for n in reps {
                *held.entry(n).or_default() += 1;
            }
        }
        // Two nodes per zone: each holds about half of the keys.
        for (n, c) in &held {
            assert!((1_800..=3_200).contains(c), "{n} holds {c} of 5,000 keys");
        }
        assert_eq!(held.len(), 6);
    }

    #[test]
    fn fewer_zones_than_copies_still_gives_n_nodes() {
        let nodes = ids(4, 21);
        for zones in [["a", "a", "b", "b"], ["a", "a", "a", "b"]] {
            let r = zoned(&nodes, &zones, 3, 128);
            for k in keys(2_000) {
                let reps = r.replicas_for_key(&k);
                assert_eq!(reps.len(), 3);
                assert!(reps[0] != reps[1] && reps[1] != reps[2] && reps[0] != reps[2]);
                let zs: Vec<&str> = reps.iter().map(|n| r.zone_of(*n)).collect();
                assert!(zs.contains(&"a") && zs.contains(&"b"), "{zs:?}");
            }
        }
    }

    #[test]
    fn placement_without_zones_is_unchanged() {
        for (seed, n) in [(30u128, 1u128), (31, 2), (32, 3), (33, 5), (34, 10)] {
            let nodes = ids(n, seed);
            let none = ring(&nodes, 3, 32);
            let one_zone = zoned(&nodes, &vec!["a"; nodes.len()], 3, 32);
            for k in keys(1_000) {
                let t = tidedb_storage::token(&k);
                let expected = first_distinct(&nodes, 3, 32, t);
                assert_eq!(none.replicas(t), expected);
                assert_eq!(one_zone.replicas(t), expected);
            }
        }
    }

    #[test]
    fn membership_changes_with_zones_replace_at_most_one_member() {
        let ks = keys(1_000);
        let mut checked = 0usize;
        for seed in 0..60u128 {
            let h = |x: u128| xxhash_rust::xxh3::xxh3_64(&(seed * 7919 + x).to_le_bytes());
            let n = 3 + (h(1) % 10) as usize;
            let zone_count = 1 + h(2) % 4;
            let nodes = ids(n as u128 + 1, 200 + seed);
            let zones: Vec<String> = (0..=n)
                .map(|i| format!("z{}", h(10 + i as u128) % zone_count))
                .collect();
            let zs: Vec<&str> = zones.iter().map(String::as_str).collect();
            let small = zoned(&nodes[..n], &zs[..n], 3, 16);
            let large = zoned(&nodes, &zs, 3, 16);
            // Adding nodes[n] (small -> large) and removing it (large -> small).
            for (old, new) in [(&small, &large), (&large, &small)] {
                let changed = nodes[n];
                for k in &ks {
                    let (a, b) = (old.replicas_for_key(k), new.replicas_for_key(k));
                    if a == b {
                        continue;
                    }
                    checked += 1;
                    assert!(
                        b.contains(&changed) || a.contains(&changed),
                        "seed {seed}: a list changed without the added or removed node"
                    );
                    let gone = a.iter().filter(|x| !b.contains(x)).count();
                    let came = b.iter().filter(|x| !a.contains(x)).count();
                    assert!(
                        gone <= 1 && came <= 1,
                        "seed {seed}, {n} nodes in {zone_count} zones: {a:?} -> {b:?}"
                    );
                }
            }
        }
        println!("{checked} changed replica lists checked over 120 membership changes");
        assert!(checked > 10_000, "{checked}");
    }

    #[test]
    fn single_node_owns_the_full_ring() {
        let node = ids(1, 7)[0];
        let r = ring(&[node], 3, 128);
        assert_eq!(r.ranges(), vec![(TokenRange::FULL, vec![node])]);
        assert_eq!(r.primary_shares()[&node], 100.0);
    }

    #[test]
    fn gained_ranges_after_join_and_removal() {
        let nodes = ids(4, 8);
        let three = ring(&nodes[..3], 3, 32);
        let four = ring(&nodes, 3, 32);
        // In a 3-node ring with RF 3 every node holds everything, so nothing is gained on join...
        for n in &nodes[..3] {
            assert!(Ring::gained_ranges(&three, &four, *n).is_empty());
        }
        // ...except by the new node, which gains exactly what it replicates.
        let gained: u128 = Ring::gained_ranges(&three, &four, nodes[3])
            .iter()
            .map(|r| r.len())
            .sum();
        let owned: u128 = four.ranges_of(nodes[3]).iter().map(|(r, _)| r.len()).sum();
        assert_eq!(gained, owned);
        // Removing a node: the survivors gain what the removed node held for them.
        for n in &nodes[..3] {
            let gained = Ring::gained_ranges(&four, &three, *n);
            for k in keys(2_000) {
                let t = tidedb_storage::token(&k);
                let expected = three.is_replica(*n, t) && !four.is_replica(*n, t);
                assert_eq!(gained.iter().any(|r| r.contains(t)), expected);
            }
        }
    }
}
