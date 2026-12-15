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
The replicas of a key SHALL be, in each region, as many distinct members of that region as the replication factor gives the region (N copies, default 3, in a cluster without regions), found by walking the ring clockwise from the key's position as the placement across regions and the zone-aware placement describe. The first member is the primary. If a region has fewer members than its copies, every member of that region SHALL be a replica.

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
Adding or removing one member SHALL change the replica list only for keys whose ring ranges move to or from that member, and SHALL replace at most one member of any list, with or without zones and regions.

#### Scenario: Adding a node
- **WHEN** a fifth node joins a four-node cluster with replication factor 3
- **THEN** every key whose replica list changed now includes the new node, and keys whose list does not include it keep their old list

#### Scenario: Membership changes with zones
- **WHEN** one node is added to or removed from many random clusters of 3 to 12 nodes in 1 to 4 zones, with replication factor 3
- **THEN** every key whose list changed has the added node in its new list (or had the removed node in its old one), and the old and new lists differ by at most one member

#### Scenario: Membership changes with regions
- **WHEN** one node is added to or removed from many random clusters of 3 to 14 nodes in 1 to 3 regions of 1 to 3 zones, with one copy count for every region or a list of counts
- **THEN** every key whose list changed has the added node in its new list (or had the removed node in its old one), the old and new lists differ by at most one member, and the lists of the other regions keep their members

### Requirement: Cluster-wide replication settings
The replication factor (a number or a list of regions with their copies) and the virtual node count SHALL be part of the cluster settings. A node whose settings differ from the cluster's SHALL be refused when it tries to join, and SHALL log the reason.

#### Scenario: Mismatched replication factor
- **WHEN** a node configured with replication factor 2 tries to join a cluster that uses 3
- **THEN** the join is refused and the node logs both values

#### Scenario: Mismatched replication list
- **WHEN** a node configured with `eu=2,us=1` tries to join a cluster that uses `eu=2,us=2`, and another with `3` tries to join a cluster that uses `eu=2,us=1`
- **THEN** both joins are refused, and each node logs both settings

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

### Requirement: Placement across regions
A number as the replication factor SHALL give every region that many copies; a list `REGION=N,...` SHALL give each listed region its count and every other region none. Each region's copies SHALL be chosen by the zone-aware walk among that region's members only. Members without a region SHALL count as one region, so without regions the list is the zone-aware list of N members.

#### Scenario: Copies per region
- **WHEN** the replica lists of many keys are computed for nodes in regions `eu` (four nodes in zones a, a, b, c) and `us` (three nodes in zones a, b, b) with replication factor `eu=3,us=2`
- **THEN** every list holds three `eu` nodes in three zones and two `us` nodes in two zones, and its first node is the first node clockwise from the key

#### Scenario: Same number of copies in each region
- **WHEN** the replica lists of many keys are computed for three nodes in `eu` and three in `us` with replication factor 2, and for nodes in `eu` and `ap` with a list that names only `eu=2`
- **THEN** each list of the first cluster holds two nodes of each region, and each list of the second holds two `eu` nodes and no `ap` node

#### Scenario: Placement without regions is unchanged
- **WHEN** the replica lists of many keys are computed for clusters in zones without regions, and for the same clusters with every node in one region
- **THEN** both give exactly the zone-aware lists, in the same order

### Requirement: Order of the replica list
The replica list SHALL hold each region's copies together, in the order the walk took them, with the regions ordered by where the walk took their first copy, so the first member clockwise from the key stays the primary when its region holds copies.

#### Scenario: Regions in walk order
- **WHEN** the replica lists of many keys are computed for nodes in regions `eu` and `us` with replication factor `eu=3,us=2`
- **THEN** each list holds its three `eu` nodes together and its two `us` nodes together, and starts with the first node clockwise from the key

### Requirement: Region of a node
A node SHALL take its region from `--region` / `TIDEDB_REGION`: empty by default, otherwise at most 64 ASCII letters, digits, `-`, `_` and `.`. `--replication-factor` SHALL accept a number from 1 to 64 or a list of distinct region names with counts from 1 to 64. With a list, a node SHALL refuse to start without a region or in a region the list does not name. With copies in at least two regions, losing every node of one region SHALL leave every key with all its copies in the other regions.

#### Scenario: Invalid region
- **WHEN** a node is started with a region of 65 characters or one containing a space or a slash
- **THEN** it exits with an error that names `region`

#### Scenario: Invalid replication factor
- **WHEN** a node is started with replication factor `0`, `65`, `eu=0`, `eu=2,eu=3`, `=2`, `eu=two` or `eu=2,`, or with `eu=2,us=1` and region `ap` or no region
- **THEN** it exits with an error that names `replication-factor` (or `region` for the region not listed)

#### Scenario: Losing a region keeps every key
- **WHEN** a six-node cluster in regions `eu` and `us` (three nodes each, in three zones) with replication factor 3 holds 200 keys, and every `us` node is stopped
- **THEN** every key reads back at `local_quorum` and at `one` through the `eu` nodes with its value
