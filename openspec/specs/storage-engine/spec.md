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
