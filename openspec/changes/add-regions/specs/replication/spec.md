## MODIFIED Requirements

### Requirement: Tunable consistency levels
Each read and write SHALL accept a consistency level: `one`, `quorum` (more than half of all N replicas, default), `all`, or `local_quorum` (see below). The coordinator SHALL answer as soon as that many of the replicas that count respond. It SHALL fail the request if they do not respond within the request timeout (default 2 seconds).

#### Scenario: Quorum write with one replica down
- **WHEN** one of the 3 replicas of a key is down and a client writes at `quorum`
- **THEN** the write succeeds once the 2 live replicas acknowledge it

#### Scenario: All write with one replica down
- **WHEN** one of the 3 replicas of a key is down and a client writes at `all`
- **THEN** the write fails with an "insufficient replicas" error that states how many replicas were required and how many answered

#### Scenario: One read with two replicas down
- **WHEN** two of the 3 replicas of a key are down and a client reads at `one`
- **THEN** the read succeeds from the remaining replica

### Requirement: Read your writes at quorum
When the read and write consistency levels together cover more than N replicas (for example `quorum` and `quorum`), a read that starts after a successful write SHALL return that write or a newer one. A read at `local_quorum` that starts after a successful `local_quorum` write coordinated in the same region SHALL return that write or a newer one.

#### Scenario: Quorum write then quorum read
- **WHEN** a client writes `v2` at `quorum` and any client then reads the key at `quorum` through any node
- **THEN** the read returns `v2` or a newer value

#### Scenario: Local quorum write then local quorum read
- **WHEN** a client writes each key at `local_quorum` through one `eu` node and then reads it at `local_quorum` through another `eu` node, while one `eu` replica of every key is down
- **THEN** every read returns the value just written

## ADDED Requirements

### Requirement: Local quorum
At `local_quorum` only the key's replicas in the coordinator's region SHALL count, and more than half of them SHALL answer. A write SHALL still be sent to every replica in every region; a read or scan SHALL ask only the counted replicas. A request at `local_quorum` to a coordinator whose region holds no replica of the key SHALL fail with `503 unavailable` and name the region.

#### Scenario: Local quorum with a region down
- **WHEN** every node of region `us` is down in a cluster with three nodes in `eu` and three in `us` and replication factor 3, and a client writes and reads through an `eu` node
- **THEN** writes and reads at `local_quorum` succeed with 2 of the 3 `eu` replicas required, and writes at `quorum` fail with `insufficient_replicas` stating that 4 were required

#### Scenario: A slow region does not delay local quorum
- **WHEN** every call to the `us` nodes waits 3 seconds while they stay up, and a client writes through an `eu` node with a 5-second request timeout
- **THEN** each write at `local_quorum` succeeds in less than 1.5 seconds, and a write at `quorum` succeeds only after at least 3 seconds

#### Scenario: Local quorum without local copies
- **WHEN** the coordinator's region holds no replica of a key and a request uses `local_quorum`
- **THEN** it fails as unavailable with a message that names the region, while `quorum` counts every replica

### Requirement: Writes reach every region
Writes acknowledged at `local_quorum` SHALL reach the replicas in other regions without client action: through the write itself, hints for replicas that missed it, read repair and anti-entropy repair, which compare every replica of a range whatever its region.

#### Scenario: Hints carry writes to a region that was down
- **WHEN** 100 keys are written at `local_quorum` through an `eu` node while every `us` node is down, and the `us` nodes are restarted
- **THEN** every `us` replica of those keys holds them, and they read back at `local_quorum` through a `us` node

#### Scenario: Repair carries writes between regions
- **WHEN** records exist only on the `eu` replicas of their keys and a repair runs on each `us` node
- **THEN** every `us` replica of those keys holds them afterwards
