## MODIFIED Requirements

### Requirement: Join through seed nodes
A node SHALL join a cluster by contacting one or more configured seed addresses. A node with no reachable seeds SHALL start as a single-node cluster when it is its own seed and knows no other member, and SHALL keep retrying the seeds otherwise.

#### Scenario: Three nodes form a cluster
- **WHEN** node A starts as its own seed, and nodes B and C start with A as their seed
- **THEN** within 10 seconds every node lists A, B and C as members with status `up`

#### Scenario: Seed temporarily unavailable
- **WHEN** a node starts while its only seed is unreachable, and the seed comes up later
- **THEN** the node joins the cluster once the seed is reachable

## ADDED Requirements

### Requirement: Members remembered across restarts
A node SHALL store the members it knows in its data directory whenever that list changes, and SHALL add them to its view when it starts, before it joins. Newer information from gossip SHALL replace what it loaded. A missing or unreadable file SHALL be logged and ignored.

#### Scenario: Restarted seed keeps its view
- **WHEN** the only seed of a three-node cluster crashes and restarts while the other nodes do not contact it, and 100 keys are then written at `quorum` through it
- **THEN** it is ready with all three nodes in its ring, and each key is on at least two of its three replicas

#### Scenario: Unreadable member file
- **WHEN** a node starts with a damaged `members.json`
- **THEN** it logs a warning naming the file and starts as it would without one
