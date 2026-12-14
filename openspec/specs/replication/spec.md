# replication Specification

## Purpose

Keeps N copies of every key on different nodes. Clients choose, per request, how many copies must answer, trading consistency against availability and latency. Replicas that miss writes are repaired.

## Requirements

### Requirement: Any node can coordinate
Any node SHALL accept any client request and act as its coordinator. The coordinator forwards the request to the key's replicas, whether or not it is one of them.

#### Scenario: Request to a non-replica
- **WHEN** a client writes a key through a node that is not one of the key's replicas
- **THEN** the write is stored on the key's replicas and the client gets a success response

### Requirement: Tunable consistency levels
Each read and write SHALL accept a consistency level: `one`, `quorum` (more than half of N, default) or `all`. The coordinator SHALL answer as soon as that many replicas respond. It SHALL fail the request if they do not respond within the request timeout (default 2 seconds).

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
When the read and write consistency levels together cover more than N replicas (for example `quorum` and `quorum`), a read that starts after a successful write SHALL return that write or a newer one.

#### Scenario: Quorum write then quorum read
- **WHEN** a client writes `v2` at `quorum` and any client then reads the key at `quorum` through any node
- **THEN** the read returns `v2` or a newer value

### Requirement: Hybrid logical clock timestamps
The coordinator SHALL stamp every write and delete with a hybrid logical clock timestamp. The stamp combines wall-clock milliseconds, a logical counter and the node ID. Timestamps from one node SHALL always increase, and a node's clock SHALL move forward past any newer timestamp it receives.

#### Scenario: Clock moves backwards
- **WHEN** a node's system clock is set back 1 minute between two writes it coordinates
- **THEN** the second write still gets a higher timestamp than the first

#### Scenario: Causal order across nodes
- **WHEN** a client writes through node A, and then overwrites the key through node B, which is a replica of the key and whose wall clock is behind
- **THEN** the overwrite has the higher timestamp, because B's clock moved past A's timestamp when B stored A's write

### Requirement: Last write wins
Replicas SHALL resolve concurrent writes to the same key by keeping the version with the highest timestamp. A read that gets different versions from replicas SHALL return the one with the highest timestamp. A tombstone SHALL count as a version.

#### Scenario: Concurrent writes converge
- **WHEN** two clients write different values to the same key at the same time through different nodes
- **THEN** after the writes finish, every replica holds the value with the higher timestamp

### Requirement: Hinted handoff
When a replica is down or times out during a write, the coordinator SHALL store a hint (the write and its target) on local disk. It SHALL deliver the hint when the target is `up` again. Hints older than a configurable window (default 3 hours) SHALL be dropped. Hints SHALL NOT count towards the consistency level.

#### Scenario: Missed write is delivered after recovery
- **WHEN** replica C is down while a key is written at `quorum`, and C is then restarted
- **THEN** within 30 seconds of C being marked `up`, C holds the write

#### Scenario: Hints survive coordinator restart
- **WHEN** the coordinator holding a hint restarts before the target recovers
- **THEN** the hint is still delivered once the target is `up`

### Requirement: Read repair
When a read sees replicas that answer with older versions than the newest one, the coordinator SHALL send the newest version to those replicas in the background. The client response SHALL NOT wait for this repair.

#### Scenario: Stale replica is fixed by a read
- **WHEN** a quorum read finds that one replica holds an older value
- **THEN** the client gets the newest value, and shortly afterwards that replica holds it too

### Requirement: Delete visibility
A delete SHALL replicate like a write. A key deleted at `quorum` SHALL read as not found at `quorum`, and older values on lagging replicas SHALL NOT bring it back.

#### Scenario: Delete while a replica is down
- **WHEN** a key is deleted at `quorum` while one replica is down, and that replica later returns holding the old value
- **THEN** quorum reads report the key as not found, and repair removes the old value from the returning replica
