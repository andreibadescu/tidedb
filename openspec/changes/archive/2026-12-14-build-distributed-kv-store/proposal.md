# Proposal

## Why

The owner needs a portfolio project that shows employers they can build, run and reason about a real distributed system. A Dynamo-style key-value database is a good fit. It is the design behind Amazon DynamoDB, Apache Cassandra and Riak. It has to handle the problems operators deal with every day: machines fail, networks split, disks lose power mid-write, and nodes join and leave. Building one in Rust shows systems skill, and later changes will add packaging and operations (Docker, Kubernetes, CI/CD, monitoring) to show DevOps skill on top of it.

The working name of the database is **TideDB**.

## What Changes

This is a new project with no existing code. The change builds the whole database:

- **Durable storage on each node.** Each node stores data in a log-structured merge tree (LSM tree), the design used by Cassandra, RocksDB and LevelDB. A write-ahead log means acknowledged writes survive a crash. Data is flushed to sorted, immutable files with bloom filters, and background compaction merges them.
- **A cluster of nodes that find each other.** Nodes find each other through seed nodes and a gossip protocol. Each node detects failed peers without a central coordinator.
- **Automatic data placement.** Consistent hashing with virtual nodes spreads keys evenly across the cluster. Adding or removing a node moves only a small share of the keys.
- **Replication with tunable consistency.** Every key is stored on N nodes (default 3). For each request the client picks how many replicas must answer: `one`, `quorum` or `all`. This is the classic consistency against availability trade-off, and the client controls it.
- **Conflict resolution.** Every write carries a hybrid logical clock timestamp. The newest write wins on every replica, so replicas end up with the same data whatever order the writes arrive in. Deletes are kept as tombstones so a deleted key does not come back.
- **Self-healing.** Three mechanisms repair replicas that miss writes:
  - Hinted handoff: a peer holds writes for an unreachable node and delivers them when it returns.
  - Read repair: a read that finds a stale replica fixes it.
  - Background anti-entropy: replicas compare data using Merkle trees and copy only the differences.
- **HTTP API.** Clients use a simple HTTP API for put, get and delete, plus cluster status and health endpoints. Nodes talk to each other over a separate internal API.
- **Command-line client.** The `tidedb` CLI reads and writes data, shows cluster status and runs a small load benchmark.
- **Operations-ready node binary.** The `tidedb-server` binary takes configuration from flags and environment variables, writes structured logs and has liveness and readiness probes. It shuts down gracefully.
- **Tests and documentation.**
  - Unit tests for each component.
  - Multi-node integration tests that start real clusters, plus failure tests that kill and restart nodes.
  - A README with a demo walkthrough.
  - A plain-language architecture guide that explains every concept.

Out of scope for this change (planned as later changes):
- Docker images, Kubernetes/Helm, CI/CD pipelines, Prometheus metrics and Grafana dashboards.
- TLS and authentication.
- Secondary indexes, range scans across the cluster, transactions and query languages.

## Capabilities

### New Capabilities
- `storage-engine`: single-node durable storage. Covers the write-ahead log, memtable, sorted tables, bloom filters, compaction, tombstones and crash recovery.
- `cluster-membership`: how nodes join a cluster, gossip their state, detect failed peers and leave on purpose.
- `data-partitioning`: how keys map to nodes. Covers consistent hashing, virtual nodes and the ordered list of replicas for each key.
- `replication`: how a coordinator node copies writes to N replicas and serves reads. Covers tunable consistency levels, timestamps and last-write-wins conflict resolution, hinted handoff and read repair.
- `anti-entropy-repair`: background comparison of replicas with Merkle trees, copying of missing or stale data, and removal of expired tombstones.
- `client-api`: the public HTTP API for key-value operations, cluster status and health probes.
- `cli-client`: the `tidedb` command-line tool for data operations, cluster inspection and benchmarking.
- `node-runtime`: node configuration, startup, structured logging and graceful shutdown.

### Modified Capabilities
None. This is a new project.

## Impact

- **Code:** a new Cargo workspace with these crates:
  - a storage library
  - a node library and the `tidedb-server` binary
  - the `tidedb` CLI binary
- **APIs:** a new public HTTP API (client-facing) and a new internal HTTP API (node to node).
- **Dependencies:** the Rust async runtime and web stack (tokio, axum, reqwest), serialization (serde, JSON, postcard), hashing and checksums, CLI parsing, and tracing for logs. All are pinned to versions published at least 7 days ago.
- **Systems:** none yet. The database runs as local processes. Container and cluster deployment comes in later changes.
