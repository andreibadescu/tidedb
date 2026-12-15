# storage-engine Specification

## Purpose

Stores key-value data durably on a single node, so that every acknowledged write survives a process crash or power loss and can be read back efficiently.

## Requirements

### Requirement: Versioned records
The storage engine SHALL store each record as a key, a value or a tombstone marker, and a timestamp. Keys are non-empty byte strings of at most 1 KiB. Values are byte strings of at most 1 MiB.

#### Scenario: Store and read a record
- **WHEN** a record with key `user:1`, value `alice` and timestamp T is written
- **THEN** reading `user:1` returns value `alice` with timestamp T

#### Scenario: Reject oversized key or value
- **WHEN** a write has an empty key, a key over 1 KiB or a value over 1 MiB
- **THEN** the write is rejected with a validation error and nothing is stored

### Requirement: Highest timestamp wins
For each key, the storage engine SHALL keep the version with the highest timestamp, whatever order the writes arrive in. A write with an older timestamp than the stored version SHALL NOT replace it.

#### Scenario: Out-of-order writes
- **WHEN** a write with timestamp 20 arrives, then a write for the same key with timestamp 10
- **THEN** reading the key returns the value written with timestamp 20

#### Scenario: Newer write replaces older
- **WHEN** a write with timestamp 10 arrives, then a write for the same key with timestamp 20
- **THEN** reading the key returns the value written with timestamp 20

### Requirement: Deletes are tombstones
A delete SHALL be stored as a tombstone with a timestamp, not by removing the data. A tombstone hides all older versions of the key. A newer write SHALL replace the tombstone.

#### Scenario: Read after delete
- **WHEN** a key is written at timestamp 10 and deleted at timestamp 20
- **THEN** reading the key reports it as not found, and the internal read reports a tombstone with timestamp 20

#### Scenario: Write after delete
- **WHEN** a key is deleted at timestamp 20 and written again at timestamp 30
- **THEN** reading the key returns the value written at timestamp 30

### Requirement: Durable acknowledged writes
The storage engine SHALL record every write in a write-ahead log before acknowledging it. With the default `always` sync mode the log SHALL be flushed to disk before acknowledgement. An `interval` mode SHALL flush on a timer, trading the last interval of writes for throughput.

#### Scenario: Crash after acknowledgement
- **WHEN** a write is acknowledged in `always` sync mode and the process is then killed without a clean shutdown
- **THEN** after restart, reading the key returns the acknowledged value

### Requirement: Crash recovery tolerates torn writes
On startup the storage engine SHALL rebuild its state from its data files and write-ahead log. A truncated or corrupt record at the end of the log SHALL be discarded. A checksum failure in a data file SHALL stop startup with an error that names the file.

#### Scenario: Torn final log record
- **WHEN** the last write-ahead log record was only partly written before a crash
- **THEN** startup succeeds, all complete records are recovered and the partial record is ignored

#### Scenario: Corrupt data file
- **WHEN** a sorted data file fails its checksum at startup
- **THEN** the node refuses to start and logs an error naming the corrupt file

### Requirement: Flush to immutable sorted files
When in-memory data exceeds a configurable size (default 4 MiB), the storage engine SHALL write it to a new immutable sorted file and then truncate the write-ahead log. Reads and writes SHALL continue during the flush.

#### Scenario: Data survives flush and restart
- **WHEN** enough data is written to trigger several flushes and the node restarts
- **THEN** every key returns its latest value

### Requirement: Fast negative lookups
Each sorted file SHALL include a bloom filter so that a lookup for a key the file does not hold usually skips reading the file. The false-positive rate SHALL be about 1% by design.

#### Scenario: Missing key
- **WHEN** a key that was never written is read from a node with several sorted files
- **THEN** the read returns not found, and most files are skipped without reading their data blocks

### Requirement: Background compaction
The storage engine SHALL merge sorted files in the background when their number passes a threshold (default 4). Compaction SHALL keep only the newest version of each key. It SHALL drop tombstones older than the grace period (default 10 days, configurable) together with the data they hide.

#### Scenario: Compaction keeps latest values
- **WHEN** compaction merges files that hold several versions of the same keys
- **THEN** every key still reads its newest version, and the number of files drops

#### Scenario: Expired tombstone is purged
- **WHEN** compaction runs and a tombstone is older than the grace period
- **THEN** the tombstone and the older versions it hides are removed from disk, and the key reads as not found

#### Scenario: Recent tombstone is kept
- **WHEN** compaction runs and a tombstone is newer than the grace period
- **THEN** the tombstone is kept

### Requirement: Range iteration
The storage engine SHALL iterate over all live records and tombstones whose key hash falls in a given hash range, so that the cluster can repair and move data.

#### Scenario: Iterate a hash range
- **WHEN** records are stored and the keys in a hash range are requested
- **THEN** exactly the records whose key hash falls in that range are returned, each with its newest version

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

### Requirement: Paged range iteration
The storage engine SHALL return one page of a token interval: the newest version of each key
(tombstones included) whose token is in the interval and that comes after a given
`(token, key)` position, in `(token, key)` order, up to a record count and a byte count, and
whether more records follow. It SHALL read the memtables and each SSTable only from that
position, without loading the rest of the interval.

#### Scenario: Pages cover a range
- **WHEN** keys with several versions are spread over the memtable and several SSTables and a hash range is read page by page with small limits
- **THEN** the pages together equal the full iteration of that range, with no key twice and each with its newest version

### Requirement: Pages always make progress
A storage engine page SHALL hold at least one record when the interval has one after the start position, whatever the record and byte limits: a limit of 0 counts as 1.

#### Scenario: Zero limits still make progress
- **WHEN** a page is read with a record limit of 0 and a byte limit of 0 from an interval whose first key has a newer version in the memtable than in an SSTable
- **THEN** the page holds exactly that key with its newest version, and more records follow
