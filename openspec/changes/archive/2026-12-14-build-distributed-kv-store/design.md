# Design

## Context

The repository is empty apart from the OpenSpec setup, so this is a greenfield build (see proposal.md, "Why"). The constraints are:

- Rust stable 1.100 on macOS (development) and Linux (later deployment targets).
- Every direct dependency is pinned to a version that was at least 7 days old when it was chosen.
- Docker, Kubernetes, CI and metrics come in later changes. This design has to leave room for them:
  - separate client and peer ports
  - all configuration through flags and environment variables
  - health probes
  - JSON logs
- Readers may be new to databases. Each decision below starts with the concept in plain words, then gives the choice, the alternatives and the trade-off.

Requirements are in `specs/*/spec.md`. This document covers only how they are met.

## Goals / Non-Goals

**Goals:**
- Correctness before speed. Every guarantee in the specs is covered by an automated test, including crash and node-failure tests.
- Code that is small enough to read in an afternoon per component, with clear module boundaries that match the concepts in the docs.
- Fast local feedback: the whole test suite, including multi-node cluster tests, runs with `cargo test` in a few minutes, with no Docker needed.
- Reasonable performance on a laptop: thousands of operations per second per node at `quorum`. The number gets measured, not promised.

**Non-Goals:**
- Matching the performance of production databases. There is no block cache, no compression and no custom allocator.
- Strong consistency (linearizability) or transactions. The system is eventually consistent, with quorum overlap. See Risks.
- Byzantine (malicious) nodes, authentication and encryption.
- Rolling upgrades between on-disk format versions. Files carry a format version so that this can be added later.

## Decisions

### 1. Cargo workspace with four crates

| Crate | Kind | Contents |
|---|---|---|
| `tidedb-types` | lib | Shared types: HLC timestamp, record, consistency level, API request/response bodies |
| `tidedb-storage` | lib | The single-node LSM storage engine. It knows nothing about networking. |
| `tidedb-node` | lib + bin `tidedb-server` | Membership, ring, coordinator, hints, repair, HTTP servers, config, logging |
| `tidedb-cli` | bin `tidedb` | Command-line client and benchmark |

- **Why:** each crate maps to one concept, can be tested on its own, and the storage engine can be benchmarked without a cluster.
- **Alternative:** one crate with modules. It is simpler, but the boundaries are easier to break and a reviewer sees less structure.

### 2. Storage engine: a log-structured merge tree (LSM tree)

**In plain words:** writing to the middle of a file on disk is slow, and appending to the end is fast. An LSM tree never edits files in place:
1. New writes go into a sorted in-memory table (the *memtable*) and are appended to a log on disk (the *write-ahead log*, WAL) so they survive a crash.
2. When the memtable is full, it is written out as an immutable sorted file (an *SSTable*, "sorted string table").
3. Over time the many small files are merged into fewer, larger ones (*compaction*).

Reads check memory first, then the files. Cassandra, RocksDB, LevelDB and ScyllaDB all use this design.

Choice and details:
- **Sort order is by `(token, key)`, where `token = xxh3_64(key)`.** The hash ring (decision 5) works on token ranges. Sorting files by token turns "give me every key in ring range X" into one sequential scan. Repair, joining and decommissioning all depend on that. Cassandra does the same. The cost is that there are no ordered scans by key, which the specs do not need.
- **Memtable:** a `BTreeMap<(u64, Bytes), Entry>` behind a lock. When it fills up (default 4 MiB), it is frozen as an *immutable memtable* and a fresh one takes writes, so writes do not stop during a flush.
- **WAL:**
  - Each record is framed as `len:u32 | crc32:u32 | payload`, with a postcard-encoded payload.
  - A new WAL segment starts each time the memtable is frozen. A segment is deleted only after its SSTable is durable and listed in the manifest.
  - On replay, the first bad CRC or short read ends the log. That is how a torn write (a record cut off by power loss) is ignored.
- **Group commit:** in `always` mode a single WAL writer thread collects every write that is waiting, appends them all, calls `fsync` once and then acknowledges all of them.
  - **Why:** `fsync` is slow, and very slow on macOS, where Rust's `sync_all` uses `F_FULLFSYNC` to flush the drive cache. Group commit shares one fsync across many concurrent writes.
  - **Alternative:** one fsync per write. It is simpler, but throughput would be limited to a few hundred writes per second.
- **SSTable file layout:**

  ```
  [data block]*         ~4 KiB blocks of sorted entries, each block CRC-checked
  [index block]         first (token,key) of every data block + its offset
  [bloom filter block]  ~10 bits per key, 7 hash functions, about 1% false positives
  [meta block]          entry count, min/max token, min/max timestamp
  [footer]              block offsets, format version, magic number, CRC
  ```

  On open, the index, bloom filter and meta are loaded into memory. Data blocks are read on demand with positional reads, and the OS page cache serves as the block cache.
  - **Bloom filter, in plain words:** a compact bit array that answers "definitely not here" or "maybe here". It lets reads skip most files.
- **Manifest:** a small JSON file that lists the live SSTables. It is replaced atomically: write a temp file, fsync it, rename it, fsync the directory. A crash therefore always leaves either the old list or the new one, never a half-written one. This is the same pattern as atomic config deploys.
- **Reads resolve by timestamp, not by file age.** Replicas can receive writes out of order (hints, repair), so "the newest file wins" would be wrong. A lookup checks the memtables and every SSTable whose bloom filter says "maybe", and keeps the highest timestamp.
  - **Shortcut:** tables are visited newest first and the scan stops once the best timestamp found is at least as high as every remaining table's `max_timestamp`.
- **Compaction is size-tiered.**
  - **Trigger:** when 4 or more SSTables of similar size exist (each within 2x of the others), they are merged with a k-way merge that keeps the highest-timestamp version per key.
  - **Tombstone purge:** a tombstone older than `gc_grace` (default 10 days) is dropped, together with the data it hides, only if no SSTable outside the compaction might contain that key (checked with the bloom filters). Otherwise an older value in another file could come back to life.
  - **Alternative:** leveled compaction (RocksDB, the LevelDB default). It reads faster but has more write amplification and more code. Size-tiered is simpler and suits write-heavy workloads, and is Cassandra's default.
- **Threading:**
  - The engine is plain synchronous Rust (std threads and files).
  - The node calls it through `tokio::task::spawn_blocking`.
  - Flush and compaction run on a background thread.
  - **Why:** file I/O is blocking anyway (tokio's `fs` is a wrapper over a thread pool), and synchronous code is easier to test and reason about.
- **Data directory lock:** an exclusive file lock (`std::fs::File::lock`) stops two processes from opening the same directory.
- **`fsync` switch:** `--unsafe-no-fsync` (like etcd's flag of the same name) turns every fsync off. It is for tests and throwaway clusters. A process crash still loses nothing, because written data is in the OS cache, but a power cut does.

```
data/
  LOCK            exclusive lock while the process runs
  node.json       node_id, cluster_name, generation
  MANIFEST        live SSTables
  wal/            000007.log ...
  sst/            000005.sst ...
  hints/          <target-node-id>.log
```

### 3. Timestamps: hybrid logical clocks (HLC)

**In plain words:** with no single master, two replicas can receive different writes for the same key. They need an ordering rule that every node computes the same way, so they end up identical. Wall clocks alone are risky because a clock can jump backwards. A hybrid logical clock is wall-clock time plus a counter. It never goes backwards, and it moves forward whenever it sees a newer timestamp from another node.

- **Timestamp layout:** `(wall_ms: u64, logical: u32, node_tiebreak: u32)`, compared field by field.
  - `node_tiebreak` comes from the node ID, so two writes never compare equal.
  - The text form is `wall_ms.logical.node`, for example `1765720000000.3.88123`, and is used in the API and logs.
- Each coordinator stamps the writes it handles. Every replica calls `observe()` on each timestamp it receives, which carries clock information around the cluster. The spec's causal-order scenario relies on this.
- **Alternative: vector clocks with siblings** (original Dynamo, Riak). They detect concurrent writes and return both values for the application to merge. This is more powerful, but it pushes complexity onto clients and is much harder to explain and test. **Last-write-wins** is what Cassandra and DynamoDB expose.
- **Guard:** a received timestamp more than `max_clock_drift` (default 60 s) ahead of the local clock is still accepted, so that replication is correct, but it is logged as a warning. That warning is the operator's signal to fix NTP.

### 4. Two HTTP listeners: client API and peer API

The node runs two axum servers:
- **Client server** (`--listen`, default `127.0.0.1:7070`): `/v1/...` and `/health/...`, with JSON or raw bodies.
- **Peer server** (`--peer-listen`, default `127.0.0.1:7071`, advertised as `--advertise`): `/internal/v1/...`, with compact binary `postcard` bodies. It handles gossip, join, replica read and write, Merkle leaves, range fetch and hint delivery.

Reasons:
- Separate ports let a later change lock down node-to-node traffic with firewall rules or Kubernetes NetworkPolicies.
- HTTP keeps everything debuggable with `curl`, and reqwest gives connection pooling and timeouts for free.
- Defaults bind to localhost, which is safe by default. Multi-host setups opt in with `0.0.0.0`.

Alternatives:
- **gRPC (tonic):** it has typed contracts and streaming, but it needs a protobuf toolchain in the build and is harder to poke at by hand. It is a reasonable later upgrade behind the same internal interface.
- **Custom TCP protocol:** it is fastest, but it means writing framing, connection management and timeouts by hand.

The coordinator talks to replicas through a `Transport` (the peer client). A local replica is called in-process without HTTP. Tests simulate network partitions by blocking addresses on the transport.

The servers use a small custom accept loop on hyper instead of `axum::serve`. Every connection task is owned by the loop, so a test can simulate `kill -9` by dropping them all at once, while a normal shutdown still drains in-flight requests.

### 5. Partitioning: consistent hashing with virtual nodes

**In plain words:** picture the hash space as a clock face. Each node places 128 markers (*virtual nodes*, or tokens) at pseudo-random spots. A key is hashed to a spot and belongs to the next N distinct nodes clockwise. Adding a node only takes over the arcs just before its markers. With plain `hash % nodes`, almost every key would move.

- **Tokens:** `xxh3_64(node_id ++ i)` for `i in 0..vnodes`. They are derived from the node ID, so they stay the same across restarts and need no coordination. They are gossiped anyway, so peers never have to recompute them.
- **Ring:** an immutable sorted `Vec<(token, node)>`, rebuilt on every membership change and swapped in behind an `RwLock<Arc<Ring>>`. Readers take a cheap clone of the `Arc`.
- **Replica list:** start at the key's token and walk clockwise, skipping nodes already chosen, until N distinct nodes are found. Ring members are those in state `up`/`down` (and `leaving` until it leaves). Nodes in state `joining` are *pending* owners (decision 6).
- **Hash function: xxh3.** It is fast, stable across versions and platforms, and well distributed. A cryptographic hash is unnecessary because keys are not adversarial in this threat model.
- **Default of 128 vnodes:** each node's share of the ring varies by roughly ±9% (1/√128). That keeps the balance requirement (70–130% of the average) safely within bounds. Fewer vnodes would make repair cheaper, but the balance would be worse.

### 6. Membership: gossip with a local failure detector

**In plain words:** nobody is in charge. Every second each node tells one random peer what it knows ("A is alive at heartbeat 812, B left, C is joining"). News spreads like a rumour and reaches all nodes in about log(N) rounds. Each node decides for itself that a peer is down if it has not heard a fresher heartbeat about that peer for 5 seconds.

- **Per-member state:** `node_id`, peer and client addresses, `generation` (incremented on each restart and stored in `node.json`), `heartbeat` (a counter the owner increments every gossip tick), `status` (`joining`, `up`, `leaving`, `left`), tokens and cluster settings.
- **Merge rule:** for each member, the entry with the higher `(generation, version)` wins. This is Cassandra's scheme. A restarted node's new generation beats any stale entry.
- **`down` stays local:** each node computes `down` from "no new heartbeat for `failure_timeout`". It is never gossiped, which avoids a node being declared dead by rumour.
- **Peer selection per round:** one random live peer. With a small probability, also one random `down` peer, so that recovery is noticed, and one seed, which helps heal network partitions.
- **Join:**
  1. The new node calls `POST /internal/v1/join` on a seed with its identity and settings.
  2. The seed rejects it if the cluster name, replication factor or vnode count differ.
  3. Otherwise the seed returns its full view, and the new node enters the cluster as `joining`.
  4. While `joining`, it is a *pending owner*. Writes for its future ranges are also sent to it (without counting towards the consistency level), but reads do not use it.
  5. It streams its future ranges from the current replicas (decision 9) and then gossips `up`.
  - **Why:** without this step, a quorum read could hit the empty new node and one stale replica and miss an acknowledged write.
- **Decommission:**
  1. The node gossips `leaving`.
  2. For each range it holds, it streams its records to the nodes that will own the range once it is gone.
  3. It gossips `left`, waits a few gossip rounds and exits with code 0.
- **Remove a dead node:** the operator calls the API on any live node. That node writes a `left` entry for the dead member with a version higher than any it has seen, and nodes that gain ranges start repair.
- **`left` entries:** kept for 3 days, so that late gossip cannot bring the node back.

### 7. Coordinator: strict quorum with parallel fan-out

**In plain words:** with N=3, a write at `quorum` waits for 2 replicas and a read at `quorum` asks 2. Any two groups of 2 out of 3 share at least one node, so the read always reaches someone who has the latest acknowledged write. That is the rule R + W > N.

- **Writes:**
  1. Stamp the write with an HLC timestamp.
  2. Send it in parallel to every replica and every pending owner.
  3. Reply as soon as W replicas acknowledge.
  4. Replicas that are down, fail or time out get a hint (decision 8).
  5. If it becomes impossible to reach W, fail fast with `insufficient_replicas`. Otherwise fail with `timeout` after the request timeout.
- **Reads:**
  1. Send to all live replicas.
  2. Reply as soon as R have answered, returning the highest timestamp seen.
  3. Collect the remaining answers in the background for a short time.
  4. Send the newest version to every replica that was behind (read repair).
  - Asking all replicas costs a little extra traffic, but it lowers tail latency and finds more stale replicas.
- **Strict quorum, not "sloppy":** original Dynamo counts writes stored on stand-in nodes towards the quorum. That improves availability during failures but breaks the R + W > N guarantee. Here hints never count. The specs promise read-your-writes at quorum, so strict wins. This is the trade-off to discuss with an interviewer: stronger consistency in exchange for lower write availability.

### 8. Hinted handoff stored on disk

- **Format:** hints go to `hints/<target>.log` in the same CRC-framed format as the WAL. Each entry is the record plus its creation time.
- **Delivery:** a task runs every 10 s. For each target that is `up`, it streams the target's hint file in batches and deletes or rotates the file once the target acknowledges.
- **Limits:**
  - Hints older than `max_hint_window` (default 3 h) are skipped and deleted. Anti-entropy repairs those keys instead, which is the same as Cassandra's `max_hint_window`.
  - A per-target size cap (default 64 MiB) protects the disk during long outages.

### 9. Anti-entropy with Merkle-style leaf hashes

**In plain words:** to find which of 1 million keys differ between two replicas without sending all of them, each side splits the range into 1,024 buckets and computes a fingerprint for each bucket. Only buckets with different fingerprints are compared in detail. A Merkle tree is a tree of these fingerprints.

- **Range unit:** each node repairs the ranges where it is the *primary* (first replica), against the other replicas. Each range is therefore repaired once per cycle, not N times.
- **Fingerprints:**
  - A leaf's hash is the XOR of `xxh3(key ++ timestamp ++ is_tombstone)` over the records in that sub-range. XOR does not depend on order, so it can be computed with one streaming scan.
  - The inner hashes of the tree are computed on top of the leaves, and the root lets two in-sync replicas confirm that quickly.
- **Exchange:**
  1. Compare roots.
  2. If they differ, fetch all 1,024 leaf hashes (8 KiB).
  3. For the leaves that differ, fetch the peer's records in those sub-ranges and send ours.
  4. Each side keeps the highest timestamp per key.
  - For a 10,000-key range with one differing key, this moves about 10 records, which is under the spec's 1% bound.
  - Walking down the tree one level at a time would save bytes but needs more round trips. Comparing leaves directly is simpler and the payload is small.
- **Trees are built on demand** by scanning the range, which is a sequential read thanks to the token sort order. Nothing has to be kept in sync on every write. That is cheap at this project's data sizes.
- **Throttling:** one range at a time, with a configurable pause between ranges, so repair yields to client traffic. `interval = 0` disables periodic repair. `POST /v1/admin/repair` runs a cycle now and returns the count of ranges compared and records transferred.
- **Membership changes:** a node that gains ranges (it is joining, or it took over from a removed node) pulls them immediately with the same mechanism (decision 6).
- **Cleanup:** runs a full compaction with a filter that drops records whose token is not in the node's current replica ranges.

### 10. Configuration, logging and shutdown

- **Config:** clap derive with `env = "TIDEDB_..."` on every argument, which gives "flag beats env beats default" for free. After parsing, a `validate()` step checks ranges and cross-field rules and fails fast with the setting's name.
- **Fast timings for tests:** gossip interval, failure timeout, hint and repair intervals are all settable, so tests can run with 100 ms gossip and a 500 ms failure timeout.
- **Logs:**
  - `tracing` with `tracing-subscriber`. The default format is human-readable.
  - `--log-format json` uses a small custom JSON formatter that always writes top-level `timestamp`, `level`, `node_id`, `message` and the event fields. The built-in JSON formatter nests span fields, which the spec does not allow.
  - The level comes from `--log-level` or `RUST_LOG`.
- **Shutdown sequence:**
  1. A SIGTERM or SIGINT handler sets readiness to false.
  2. axum's graceful shutdown stops accepting connections and waits up to `drain_timeout` (default 10 s) for in-flight requests.
  3. Background tasks are cancelled through a `CancellationToken` from tokio-util.
  4. The memtable is flushed and the WAL synced, then the process exits with code 0.
- **Readiness:** `ready` becomes true only after WAL replay, after joining (state `up`, or the single-node seed case) and before shutdown begins. This prepares for the Kubernetes probes in a later change.

### 11. Dependencies (direct, pinned with `=` in Cargo.toml; `Cargo.lock` committed)

| Purpose | Crate (version eligible on 2026-12-07) |
|---|---|
| Async runtime | tokio 1.54.1, tokio-util 0.7.20, futures 0.3.34 |
| HTTP server and client | axum 0.8.9, reqwest 0.13.5 (rustls, no OpenSSL) |
| Serialization | serde 1.0.228, serde_json 1.0.156, postcard 1.2.0 |
| CLI and config | clap 4.6.10 (derive, env) |
| Logging | tracing 0.1.44, tracing-subscriber 0.3.23 |
| Hashing and checksums | xxhash-rust 0.8.21 (xxh3), crc32fast 1.5.6 |
| HTTP server internals | hyper 1.13.0, hyper-util 0.1.21 (custom accept loop, see decision 4) |
| Utilities | uuid 1.29.3 (v4), rand 0.10.4, thiserror 2.0.21, anyhow 1.0.105 |
| Benchmark | hdrhistogram 7.6.0 |
| Tests only | tempfile 3.27.0, proptest 1.12.0 |

- **Error handling:** `thiserror` for library error types and `anyhow` only in the binaries.
- **Transitive dependencies:** a script under `scripts/` checks every crate in `Cargo.lock` against the 7-day rule using the crates.io API. If something resolves too new, `cargo update --precise` pins it back.

### 12. Testing strategy

- **Unit tests** in each module, for example:
  - WAL torn-tail recovery
  - SSTable round trip and corruption detection
  - bloom filter false-positive rate
  - HLC monotonic behaviour under clock regression
  - ring balance and minimal movement
  - gossip merge rules
- **Model-based property test** for storage: random puts, deletes, flushes, compactions and restarts are applied both to the engine and to a simple `BTreeMap` model, and the two must agree on every read.
- **In-process cluster harness** (`tidedb-node/tests/`):
  - Starts N nodes in one test process on port 0, each with its own temp directory and fast timings.
  - Can stop a node without a clean shutdown (a simulated crash), start it again with the same directory, or block traffic to it through the transport.
  - Every replication, membership and repair scenario in the specs becomes a test here.
- **Process tests** use the real `tidedb-server` binary (`CARGO_BIN_EXE_*`) for scenarios that need a real process: SIGTERM, JSON log format, env-var config, exit codes, and the CLI against a running node.
- **Chaos test (ignored by default; run with `cargo test -- --ignored chaos`):**
  - Concurrent writers at `quorum` while nodes are killed and restarted at random.
  - At the end, a repair runs and every acknowledged write must be readable at `quorum` with its value or a newer one.
- **Local demo:** `scripts/cluster.sh up|down|kill <n>|restart <n>|status` runs a 3-node cluster from the release build, for demos and manual exploration.

## Risks / Trade-offs

- **[Last-write-wins loses one of two truly concurrent writes]** → This is documented as a known property of the model, not a bug. The architecture doc explains when it matters and what vector clocks would change.
- **[Clock skew between nodes can order non-causal writes "wrong"]** → HLC fixes backward jumps and causal chains through replicas. Large skew is surfaced with drift warnings. The operations doc says NTP is required.
- **[Removing a dead node shrinks replica overlap until repair finishes]** → Repair starts immediately for gained ranges. The runbook says to wait for the repair report before removing another node.
- **[A node down longer than `gc_grace` can bring deleted data back]** → This is documented in the runbook ("wipe and rejoin"). On startup, the node logs a loud warning if its last-seen time is older than `gc_grace`.
- **[Repair scans cost I/O on large data sets]** → It is throttled, one range at a time, and the interval can be configured. At portfolio data sizes the cost is small.
- **[HTTP and postcard are slower than a custom binary protocol]** → This is accepted. `ReplicaClient` keeps the transport replaceable, and benchmarks will show where time goes.
- **[A crash during a flush or compaction can leave orphan files]** → The manifest is the source of truth. On startup, any `.sst` not in the manifest and any `.tmp` file is deleted.
- **[Timing-dependent cluster tests can be flaky]** → Tests wait with polling and deadlines ("eventually within X"), never with fixed sleeps. Timings are shortened in tests but kept proportional.
- **[Scope is large for one change]** → `tasks.md` is ordered so that each group ends in a working, tested state. The project can be demonstrated after any group from 4 onward.

## Migration Plan

There is no migration, because this is a new system.
- Every on-disk file (WAL segment, SSTable, hint log, `node.json`, manifest) carries a format version, so later changes can add upgrade paths.
- Rollback is not applicable until there are users.

## Open Questions

- **Project name:** "TideDB" is a working name. Renaming before the first public push is a search-and-replace and changes no design.
- **License:** MIT or Apache-2.0 dual licensing (the Rust community default) is assumed. The owner can change it before publishing.
