## MODIFIED Requirements

### Requirement: Stable node identity
Each node SHALL have a unique node ID and an advertised address. The ID, the node's zone and its region SHALL be stored in the data directory on first start and reused after restart. A node SHALL refuse to start if its data directory belongs to a different cluster name, or if it is started with a zone or a region other than the one stored.

#### Scenario: Restart keeps identity
- **WHEN** a node is stopped and started again with the same data directory
- **THEN** it rejoins with the same node ID and the same ring positions

#### Scenario: Wrong cluster
- **WHEN** a node is started with a cluster name that differs from the one stored in its data directory
- **THEN** it exits with an error that names both cluster names

#### Scenario: Zone change refused
- **WHEN** a node whose data directory was created in zone `a` (or without a zone) is started with zone `b`
- **THEN** it exits with an error that names both zones and says to decommission the node and add it again

#### Scenario: Region change refused
- **WHEN** a node whose data directory was created in region `eu` (or without a region, as before regions) is started with region `us`
- **THEN** it exits with an error that names both regions and says to decommission the node and add it again

### Requirement: Zones travel with member state
Every message that carries a member's state (gossip, gossip replies, join requests and join replies) SHALL carry that member's zone and region, after all the fields that version 0.2 reads, so that 0.2 nodes and newer nodes can still read each other's messages. A node SHALL keep the zone and region it knows for a member when a newer state of that member comes without them, and SHALL rebuild its ring when it learns them.

#### Scenario: Zones reach every node
- **WHEN** a six-node cluster in three zones forms, each node joining through the first
- **THEN** every node's cluster status shows every member's zone, and all nodes compute the same replica list for every key

#### Scenario: Messages stay readable by 0.2 nodes
- **WHEN** gossip, gossip reply, join request and join reply messages with zones and regions are decoded with the 0.2 message types, and 0.2 messages are decoded with the new types
- **THEN** the 0.2 types read every member field unchanged, and the new types read the 0.2 messages with no zones or regions and report that the sender is a 0.2 node

#### Scenario: Adding a zone to a running cluster
- **WHEN** a node in zone `b` joins a three-node cluster whose nodes have no zone, with replication factor 3 and 200 keys
- **THEN** the new node becomes a replica of every key, holds all 200 keys once it is `up`, and every key reads back at `quorum` with one of the old nodes stopped

#### Scenario: Regions reach every node
- **WHEN** a five-node cluster in regions `eu` (three nodes) and `us` (two nodes) with replication factor `eu=2,us=1` forms, each node joining through the first
- **THEN** every node's cluster status shows every member's region and zone, all nodes compute the same replica list for every key, and each list holds two `eu` nodes and one `us` node

## ADDED Requirements

### Requirement: Messages from 0.2 nodes
A node SHALL treat a message that ends before the zones and regions as coming from a 0.2 node, and SHALL log a warning, at most once a minute, when it receives one while it or a known member has a zone or a region. A field at the end of a message that cannot be decoded for another reason than the end of the input SHALL be ignored, logged at debug level, and not taken as a sign of a 0.2 sender.

#### Scenario: Unreadable trailing field
- **WHEN** the zone and region list at the end of a gossip message holds invalid data (a zone that is not UTF-8), and when the list is missing
- **THEN** both decode with their other fields and no zones, the damaged list is classed as unreadable (logged at debug level) and only the missing list marks the sender as a 0.2 node

#### Scenario: Warning about 0.2 nodes
- **WHEN** a node with a zone or region, or one that knows a member with one, receives gossip from a 0.2 node twice within a minute, and a node without zones or regions receives it
- **THEN** the first node warns once that 0.2 nodes ignore zones and regions and should be upgraded, and the second does not warn
