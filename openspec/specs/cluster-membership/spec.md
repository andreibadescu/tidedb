# cluster-membership Specification

## Purpose

Lets nodes form a cluster without a central coordinator. Each node finds its peers, shares what it knows about them and decides for itself which peers are up or down.

## Requirements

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

### Requirement: Join through seed nodes
A node SHALL join a cluster by contacting one or more configured seed addresses. A node with no reachable seeds SHALL start as a single-node cluster when it is its own seed and knows no other member, and SHALL keep retrying the seeds otherwise.

#### Scenario: Three nodes form a cluster
- **WHEN** node A starts as its own seed, and nodes B and C start with A as their seed
- **THEN** within 10 seconds every node lists A, B and C as members with status `up`

#### Scenario: Seed temporarily unavailable
- **WHEN** a node starts while its only seed is unreachable, and the seed comes up later
- **THEN** the node joins the cluster once the seed is reachable

### Requirement: Gossip spreads membership state
Each node SHALL send its membership view to at least one random live peer about once a second. Views SHALL be merged so that the most recent information about each member wins. A node SHALL NOT need to talk to every peer directly to learn about it.

#### Scenario: Indirect discovery
- **WHEN** node C joins through seed B, and node A knows only B
- **THEN** node A learns about C through gossip without contacting C first

### Requirement: Failure detection
A node SHALL mark a peer `down` when it has received no new heartbeat from that peer for a configurable timeout (default 5 seconds). It SHALL mark the peer `up` again when a newer heartbeat arrives. A `down` member SHALL keep its ring positions.

#### Scenario: Peer crashes
- **WHEN** node C is killed in a three-node cluster
- **THEN** within 10 seconds nodes A and B report C as `down`, and the ring still lists C's positions

#### Scenario: Peer recovers
- **WHEN** a `down` node is restarted
- **THEN** within 10 seconds the other nodes report it as `up`

### Requirement: Restart with a new address
A node that restarts with a new advertised address SHALL keep its ID. Peers SHALL use the new address once the node has gossiped it.

#### Scenario: Address change
- **WHEN** a node restarts with the same data directory and a different port
- **THEN** the other nodes send requests for its keys to the new address

### Requirement: Planned leave
An operator SHALL be able to remove a node from the cluster on purpose. The leaving node SHALL first hand its data to the nodes that take over its key ranges. It SHALL then be marked `left` and its ring positions removed. A `left` node SHALL NOT be re-added by stale gossip. A decommission SHALL run to the end even if the client that requested it disconnects, and a decommission request that arrives while one is running SHALL wait for and return that one's result.

#### Scenario: Decommission a node
- **WHEN** an operator decommissions node D in a four-node cluster with replication factor 3
- **THEN** D's data is copied to the new owners, D is marked `left` on all nodes, and every key stays readable at `quorum`

#### Scenario: Client disconnects during a decommission
- **WHEN** the client that requested a decommission disconnects while the node is handing its data over
- **THEN** the node still finishes: it becomes `left` on every node and its keys stay readable at `all`

#### Scenario: Repeated decommission request
- **WHEN** a second decommission request reaches a node while its decommission is running
- **THEN** the second request waits and returns the same completed result as the first

### Requirement: Removing a dead node
An operator SHALL be able to remove a member that is permanently `down` and will not return. The remaining replicas SHALL then restore the replication factor through repair.

#### Scenario: Replace a dead node
- **WHEN** an operator removes a `down` node from a four-node cluster
- **THEN** the node is marked `left` on all live nodes and its ranges are reassigned, and after repair each key has 3 replicas again

### Requirement: Decommissioned node stays idle
A decommissioned node that is started again with the same data directory SHALL NOT try to rejoin the cluster. It SHALL keep running with `/health/live` returning `200` and `/health/ready` returning `503`, and log that it was decommissioned. This prevents a crash loop under supervisors that restart it, such as Kubernetes before the pod is removed.

#### Scenario: Decommissioned node restarted
- **WHEN** a decommissioned node is started again with the same data directory
- **THEN** it does not rejoin, `/health/live` returns `200`, `/health/ready` returns `503`, and the other nodes still see it as `left`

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

### Requirement: Members remembered across restarts
A node SHALL store the members it knows in its data directory whenever that list changes, and SHALL add them to its view when it starts, before it joins. Newer information from gossip SHALL replace what it loaded. A missing or unreadable file SHALL be logged and ignored.

#### Scenario: Restarted seed keeps its view
- **WHEN** the only seed of a three-node cluster crashes and restarts while the other nodes do not contact it, and 100 keys are then written at `quorum` through it
- **THEN** it is ready with all three nodes in its ring, and each key is on at least two of its three replicas

#### Scenario: Unreadable member file
- **WHEN** a node starts with a damaged `members.json`
- **THEN** it logs a warning naming the file and starts as it would without one
