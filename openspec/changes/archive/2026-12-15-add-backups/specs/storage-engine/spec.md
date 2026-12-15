## ADDED Requirements

### Requirement: Snapshots
The storage engine SHALL take a snapshot into a new directory by flushing the memtable and
hard-linking every live sorted file into it, together with the list of those files, while no
flush or compaction runs. A snapshot SHALL hold every record written before it and none written
after, and SHALL stay readable after compaction deletes the files it was taken from.

#### Scenario: Snapshot holds every acknowledged write
- **WHEN** records are written (the last ones still only in the memtable) and a snapshot is taken
- **THEN** the snapshot's files are hard links of the engine's live files (the same inode), and reading the snapshot returns exactly the newest version of every key written before, tombstones included

#### Scenario: Snapshot outlives compaction
- **WHEN** after a snapshot more records are written and compaction merges and deletes the files the snapshot was taken from
- **THEN** the snapshot still returns exactly the records from before it, and none written after

#### Scenario: Snapshot into an existing directory refused
- **WHEN** a snapshot is requested into a directory that already exists
- **THEN** the engine refuses with an error and leaves the directory unchanged

### Requirement: Reading snapshots
The storage engine SHALL open the sorted files of one or more snapshots read-only and merge
them, returning the newest version of each key, tombstones included, in key-hash order.

#### Scenario: Merged snapshots keep the newest version
- **WHEN** two snapshots hold different versions of the same keys, some of them tombstones
- **THEN** merging them returns each key once, with its highest-timestamp version, in key-hash order
