## MODIFIED Requirements

### Requirement: Stable node identity
Each node SHALL have a unique node ID and an advertised address. The ID and the node's zone SHALL be stored in the data directory on first start and reused after restart. A node SHALL refuse to start if its data directory belongs to a different cluster name, or if it is started with a zone other than the one stored.

#### Scenario: Restart keeps identity
- **WHEN** a node is stopped and started again with the same data directory
- **THEN** it rejoins with the same node ID and the same ring positions

#### Scenario: Wrong cluster
- **WHEN** a node is started with a cluster name that differs from the one stored in its data directory
- **THEN** it exits with an error that names both cluster names

#### Scenario: Zone change refused
- **WHEN** a node whose data directory was created in zone `a` (or without a zone) is started with zone `b`
- **THEN** it exits with an error that names both zones and says to decommission the node and add it again

## ADDED Requirements

### Requirement: Zones travel with member state
Every message that carries a member's state (gossip, gossip replies, join requests and join replies) SHALL carry that member's zone, after all the fields that version 0.2 reads, so that 0.2 nodes and newer nodes can still read each other's messages. A node SHALL keep the zone it knows for a member when a newer state of that member comes without one, and SHALL rebuild its ring when it learns a member's zone.

#### Scenario: Zones reach every node
- **WHEN** a six-node cluster in three zones forms, each node joining through the first
- **THEN** every node's cluster status shows every member's zone, and all nodes compute the same replica list for every key

#### Scenario: Messages stay readable by 0.2 nodes
- **WHEN** gossip, gossip reply, join request and join reply messages with zones are decoded with the 0.2 message types, and 0.2 messages are decoded with the new types
- **THEN** the 0.2 types read every member field unchanged, and the new types read the 0.2 messages with no zones

#### Scenario: Adding a zone to a running cluster
- **WHEN** a node in zone `b` joins a three-node cluster whose nodes have no zone, with replication factor 3 and 200 keys
- **THEN** the new node becomes a replica of every key, holds all 200 keys once it is `up`, and every key reads back at `quorum` with one of the old nodes stopped
