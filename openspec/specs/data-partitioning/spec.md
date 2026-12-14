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
The replicas of a key SHALL be the first N distinct members found by walking the ring clockwise from the key's position. N is the replication factor (default 3). The first member is the primary. If the cluster has fewer than N members, every member SHALL be a replica.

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
Adding or removing one member SHALL change the replica list only for keys whose ring ranges move to or from that member.

#### Scenario: Adding a node
- **WHEN** a fifth node joins a four-node cluster with replication factor 3
- **THEN** every key whose replica list changed now includes the new node, and keys whose list does not include it keep their old list

### Requirement: Cluster-wide replication settings
The replication factor and virtual node count SHALL be part of the cluster settings. A node whose settings differ from the cluster's SHALL be refused when it tries to join, and SHALL log the reason.

#### Scenario: Mismatched replication factor
- **WHEN** a node configured with replication factor 2 tries to join a cluster that uses 3
- **THEN** the join is refused and the node logs both values
