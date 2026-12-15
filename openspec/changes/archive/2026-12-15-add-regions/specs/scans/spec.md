## MODIFIED Requirements

### Requirement: Scan pages merge replicas
For each token interval, the coordinator SHALL ask as many replicas as the consistency level
requires (at `local_quorum`, only replicas in its own region) and return the version with the
highest timestamp of each key they hold. A replica's answer that was cut short (by its record
or byte limit) SHALL only count up to its last record: the page SHALL end there and SHALL NOT
return keys after it from other replicas. Scans SHALL NOT write to replicas.

#### Scenario: Scan at all returns the newest version
- **WHEN** one replica of some keys holds newer versions or deletes the others lack, and a client scans at `all`
- **THEN** the scan returns the newer versions and leaves the deleted keys out

#### Scenario: Short replica answer hides no key
- **WHEN** keys with large values exist only on one replica, keys with small values on another, and a client scans at `all` with pages cut by the byte limit
- **THEN** every key is returned exactly once

#### Scenario: Scan at local quorum with a region down
- **WHEN** every `us` node is down in a cluster with three nodes in `eu` and three in `us` and replication factor 3, and a client scans through an `eu` node
- **THEN** the scan at `local_quorum` returns every key, and the scan at `quorum` gets `503 insufficient_replicas`
