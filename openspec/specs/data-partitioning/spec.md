# data-partitioning Specification

## Purpose

Decides which nodes store each key. Data is spread evenly across the cluster, and adding or removing a node moves only a small share of the keys.

## Requirements

### Requirement: Consistent hash ring
Every key SHALL map to a position on a 64-bit hash ring through a stable hash function, so the same key maps to the same position on every node and every version. Each member SHALL own a configurable number of positions (virtual nodes, default 128).

#### Scenario: Deterministic placement
- **WHEN** two nodes with the same ring membership compute the owners of key `order:42`
- **THEN** both return the same ordered list of nodes

### Requirement: Replica list per key
The replicas of a key SHALL be N distinct members (N is the replication factor, default 3), found by walking the ring clockwise from the key's position as the zone-aware placement describes. The first member is the primary. If the cluster has fewer than N members, every member SHALL be a replica.

#### Scenario: Three distinct replicas
- **WHEN** the replica list is computed in a five-node cluster with replication factor 3
- **THEN** it contains 3 different nodes in ring order

#### Scenario: Small cluster
- **WHEN** the replica list is computed in a two-node cluster with replication factor 3
- **THEN** it contains both nodes

### Requirement: Even data spread
With the default virtual node count, each member of a cluster of up to 10 equal nodes SHALL own between 70% and 130% of the average share of the ring.

#### Scenario: Balance check
- **WHEN** 100,000 random keys are placed on a five-node ring
- **THEN** each node is the primary for between 14,000 and 26,000 of them

### Requirement: Minimal movement on membership change
Adding or removing one member SHALL change the replica list only for keys whose ring ranges move to or from that member, and SHALL replace at most one member of any list, with or without zones.

#### Scenario: Adding a node
- **WHEN** a fifth node joins a four-node cluster with replication factor 3
- **THEN** every key whose replica list changed now includes the new node, and keys whose list does not include it keep their old list

#### Scenario: Membership changes with zones
- **WHEN** one node is added to or removed from many random clusters of 3 to 12 nodes in 1 to 4 zones, with replication factor 3
- **THEN** every key whose list changed has the added node in its new list (or had the removed node in its old one), and the old and new lists differ by at most one member

### Requirement: Cluster-wide replication settings
The replication factor and virtual node count SHALL be part of the cluster settings. A node whose settings differ from the cluster's SHALL be refused when it tries to join, and SHALL log the reason.

#### Scenario: Mismatched replication factor
- **WHEN** a node configured with replication factor 2 tries to join a cluster that uses 3
- **THEN** the join is refused and the node logs both values

### Requirement: Zone-aware placement
The walk SHALL first take only members whose zone holds no copy yet, until N members are taken or every zone of the ring holds a copy, and then continue from the key's position with the members not taken yet, in ring order. Members without a zone SHALL count as one zone, so without zones the replicas are the first N distinct members clockwise.

#### Scenario: Copies in different zones
- **WHEN** the replica lists of many keys are computed in a cluster of six nodes, two in each of three zones, with replication factor 3
- **THEN** every list holds one node of each zone, and its first node is the first node clockwise from the key

#### Scenario: Fewer zones than copies
- **WHEN** the replica lists of many keys are computed in a cluster of four nodes in two zones with replication factor 3
- **THEN** every list holds three different nodes from both zones

#### Scenario: Placement without zones is unchanged
- **WHEN** the replica lists of many keys are computed for a cluster without zones and for the same cluster with every node in one zone
- **THEN** both give exactly the lists of the first N distinct nodes clockwise, in the same order

### Requirement: Zone of a node
A node SHALL take its zone (a rack, an availability zone or another failure domain) from `--zone` / `TIDEDB_ZONE`: empty by default, otherwise at most 64 ASCII letters, digits, `-`, `_` and `.`. With at least N zones and the same number of nodes in each, losing every node of one zone SHALL leave every key with a majority of its replicas.

#### Scenario: Losing a zone keeps every key readable
- **WHEN** a six-node cluster in three zones (two nodes each) with replication factor 3 holds 300 keys written at `quorum`, and both nodes of one zone are stopped
- **THEN** every key is held by one node of each zone, every key reads back at `quorum` with its value, and new writes at `quorum` succeed

#### Scenario: Invalid zone
- **WHEN** a node is started with a zone of 65 characters or one containing a space or a slash
- **THEN** it exits with an error that names `zone`
