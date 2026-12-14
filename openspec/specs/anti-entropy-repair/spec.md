# anti-entropy-repair Specification

## Purpose

Finds and fixes differences between replicas in the background, including keys nobody reads, so that replicas match even after long outages, lost hints or membership changes.

## Requirements

### Requirement: Merkle tree comparison
For each key range two nodes both replicate, the nodes SHALL compare Merkle tree hashes and exchange records only for the parts of the range whose hashes differ. Replicas that already match SHALL be confirmed by exchanging only tree hashes.

#### Scenario: Identical replicas
- **WHEN** two replicas hold the same data for a range and repair runs
- **THEN** no records are transferred and the range is reported as in sync

#### Scenario: One key differs
- **WHEN** two replicas of a range with 10,000 keys differ in one key and repair runs
- **THEN** both replicas end up holding the newest version of that key, and fewer than 1% of the range's records are transferred

### Requirement: Periodic background repair
Each node SHALL run anti-entropy with the other replicas of each of its ranges on a configurable interval (default 10 minutes, 0 disables it). It SHALL limit work so that repair does not starve client requests. An operator SHALL be able to start a repair on demand.

#### Scenario: Lost hint is repaired
- **WHEN** a replica misses a write, its hint expires before delivery, and a repair cycle then runs
- **THEN** the replica holds the write

#### Scenario: Manual repair
- **WHEN** an operator triggers a repair on a node through the API
- **THEN** the node repairs all its ranges and reports how many ranges it compared and how many records it transferred

### Requirement: Repair after membership change
When a node joins or a member is removed, the nodes that gain a range SHALL get its data from current replicas through repair. They SHALL do this without waiting for the next periodic cycle.

#### Scenario: New node gets its data
- **WHEN** a fourth node joins a three-node cluster holding 1,000 keys
- **THEN** within 60 seconds the new node holds every key whose replica list now includes it

### Requirement: Tombstones are repaired before they expire
Tombstones SHALL be transferred by repair like any other record. The operator documentation SHALL state that a node down for longer than the tombstone grace period must have its data wiped before it rejoins, so that it cannot bring back deleted data.

#### Scenario: Delete reaches a lagging replica
- **WHEN** a replica misses a delete and a repair cycle runs within the grace period
- **THEN** the replica stores the tombstone and the key reads as not found on that replica

### Requirement: Cleanup of data a node no longer owns
After a membership change, an operator SHALL be able to remove from a node the data for ranges it no longer replicates.

#### Scenario: Cleanup after a node joins
- **WHEN** a node joins, repair finishes, and an operator runs cleanup on an existing node
- **THEN** that node deletes records for keys it is no longer a replica of, and every key stays readable at `quorum`
