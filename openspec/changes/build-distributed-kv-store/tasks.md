# Tasks

## 1. Workspace and tooling

- [x] 1.1 Create the Cargo workspace (`crates/tidekv-types`, `crates/tidekv-storage`, `crates/tidekv-node` with bin `tidekv-server`, `crates/tidekv-cli` with bin `tidekv`), `rust-toolchain.toml` (stable), `.gitignore`, `rustfmt.toml` and MIT/Apache-2.0 license files; verify `cargo build --workspace` succeeds
- [x] 1.2 Add the pinned direct dependencies from design.md §11 to each crate and commit `Cargo.lock`; verify `cargo build --workspace` and `cargo clippy --workspace --all-targets -- -D warnings` pass
- [x] 1.3 Add `scripts/check-dep-age.sh` that checks every crate in `Cargo.lock` against the 7-day publish rule via the crates.io API, and pin back any transitive crate that fails; verify the script exits 0
- [x] 1.4 Create `README.md` (project pitch, status, build/test commands) and `AGENTS.md` (build, test, lint and verification commands for future sessions); verify the commands listed in both run as written

## 2. Shared types and hybrid logical clock

- [x] 2.1 Implement `Timestamp` (wall_ms, logical, node tiebreak) with total ordering, `Display`/`FromStr` text form `wall.logical.node` and serde support; verify with unit tests for ordering and text round trip
- [x] 2.2 Implement the HLC (`now()`, `observe()`, drift warning above `max_clock_drift`) with an injectable clock source; verify unit tests for "clock moves backwards", "observe a newer remote timestamp" and drift warnings
- [x] 2.3 Implement `Record` (key, value-or-tombstone, timestamp), key/value size validation, `Consistency` (`one`/`quorum`/`all` with `required(n)`) and the public API request/response types; verify unit tests for validation limits, `required(3)` = 1/2/3 and invalid consistency parsing
- [x] 2.4 Start `docs/architecture.md` with an overview diagram and a plain-language section on timestamps, HLC and last-write-wins; verify the doc renders and its examples match the implemented text format

## 3. Storage engine

- [x] 3.1 Implement token computation (`xxh3_64(key)`) and the memtable ordered by `(token, key)` that keeps the highest-timestamp version per key; verify unit tests for out-of-order writes, tombstones and newer-write-replaces-older
- [x] 3.2 Implement WAL segments with `len|crc|payload` framing, `always` (group commit) and `interval` sync modes, and replay that stops at the first torn/corrupt record; verify unit tests for round trip, truncated tail and corrupted tail
- [x] 3.3 Implement the bloom filter; verify a unit test that measures a false-positive rate of 0.5%–2% on 100,000 keys
- [x] 3.4 Implement the SSTable writer and reader (data blocks with CRC, index, bloom, meta, versioned footer) with point lookup and token-range iteration; verify unit tests for round trip, lookup of missing keys, range iteration and detection of a flipped byte as a checksum error naming the file
- [x] 3.5 Implement the atomic manifest, data-dir `LOCK`, memtable freeze/flush to SSTable with WAL segment deletion, and startup recovery (manifest load, orphan cleanup, WAL replay); verify tests for "data survives flush and restart", "crash after acknowledgement" (drop engine without flush, reopen) and "second process cannot open the same directory"
- [x] 3.6 Implement the read path across memtables and SSTables, resolving by highest timestamp with bloom skipping and the `max_timestamp` early exit; verify unit tests that place older versions in newer files and still read the newest
- [x] 3.7 Implement background size-tiered compaction with tombstone purge after `gc_grace` (only when no outside table may contain the key) and an optional keep-filter for cleanup; verify tests for "compaction keeps latest values", "expired tombstone is purged", "recent tombstone is kept" and "purge does not resurrect data in another table"
- [x] 3.8 Expose the synchronous engine API (`put`, `get`, `delete`, `scan_range`, `flush`, `compact`, `close`) and add a model-based property test (random ops, flushes, compactions, reopen) against a `BTreeMap` model; verify `cargo test -p tidekv-storage` passes with at least 256 property cases
- [x] 3.9 Add a storage micro-benchmark (example binary) printing writes/s and reads/s, and write the storage section of `docs/architecture.md` (LSM, WAL, fsync/group commit, SSTables, bloom filters, compaction, tombstones, crash recovery) in plain language; verify the benchmark runs and the doc matches the file layout implemented

## 4. Single-node server

- [x] 4.1 Implement `Config` with clap derive (every setting has a flag, a `TIDEKV_` env var and a documented default) and `validate()`; verify unit tests for env config, flag-over-env precedence and `--replication-factor 0` failing with the setting name
- [x] 4.2 Implement node identity in `node.json` (UUID node ID, cluster name, generation incremented per start) and the cluster-name mismatch check; verify tests for "restart keeps identity" and "wrong cluster" error naming both names
- [x] 4.3 Implement structured logging (human default, `--log-format json` with top-level `timestamp`, `level`, `node_id`, `message`) and log startup, flushes and compactions; verify a process test that parses every stdout line of a JSON-mode node as JSON with those fields
- [x] 4.4 Implement the client HTTP server: `PUT/GET/DELETE /v1/kv/{key}` against local storage, the JSON error envelope and status codes, `/health/live` and `/health/ready`; verify integration tests for successful put, existing and missing key, delete then get, invalid consistency, oversized values (`413`) and readiness during WAL replay
- [x] 4.5 Implement graceful shutdown (readiness false, stop accepting, drain up to `drain_timeout`, cancel tasks, flush, exit 0) on SIGTERM/SIGINT; verify a process test that sends SIGTERM during writes and then checks exit code 0 and that every acknowledged write is readable after restart
- [x] 4.6 Write `docs/operations.md` with the configuration reference (every flag, env var and default) and how to run a single node; verify every documented flag exists in `tidekv-server --help`

## 5. Partitioning

- [x] 5.1 Implement deterministic token generation per node (`xxh3_64(node_id ++ i)`), the immutable `Ring` and the replica-list walk (N distinct members, small-cluster fallback, pending owners kept separate); verify unit tests for deterministic placement, three distinct replicas and the two-node cluster case
- [x] 5.2 Add ring balance and minimal-movement tests; verify that with 128 vnodes each of 5 nodes is primary for 14,000–26,000 of 100,000 random keys, and that adding a node changes only lists that now include it
- [x] 5.3 Write the partitioning section of `docs/architecture.md` (hash ring, virtual nodes, replica lists, why not `hash % n`); verify the doc's numbers match the balance test output

## 6. Cluster membership

- [x] 6.1 Implement the peer HTTP server and peer client (postcard bodies, pooled reqwest client, per-request timeouts) behind a `ReplicaClient`-style transport trait with an in-process implementation for local calls; verify a unit/integration test of a round-trip internal call
- [x] 6.2 Implement member state, the `(generation, version)` merge rule, heartbeat ticks and gossip rounds (random live peer, occasional down peer and seed); verify unit tests for merge precedence, restart generation winning over stale entries, and `left` not being revived by stale gossip
- [x] 6.3 Implement the join handshake through seeds (settings validation, retry while seeds are unreachable, self-seed single-node start) with a bootstrap hook that completes immediately for now; verify tests for "mismatched replication factor" refusal and "seed temporarily unavailable"
- [x] 6.4 Implement the local failure detector (`down` after `failure_timeout`, `up` on newer heartbeat, ring positions kept) and ring rebuild on membership change; verify tests for peer crash and peer recovery within the spec deadlines
- [x] 6.5 Build the in-process cluster test harness (start N nodes on port 0 with temp dirs and fast timings, crash, restart with the same dir, partition a node via the transport trait, `eventually(deadline, cond)` helper); verify tests for "three nodes form a cluster", "indirect discovery" and "address change"
- [x] 6.6 Implement `GET /v1/cluster` (cluster name, RF, members with status, positions and ring share); verify a test that a healthy 3-node cluster reports three `up` members whose shares sum to 100%
- [x] 6.7 Write the membership section of `docs/architecture.md` (gossip, heartbeats, generations, failure detection, why `down` is local); verify it describes the implemented defaults

## 7. Replication and coordination

- [x] 7.1 Implement internal replica write and read endpoints that store records with HLC `observe()`; verify a test that a replica's clock moves past received timestamps
- [x] 7.2 Implement the write coordinator (HLC stamping, parallel fan-out to replicas and pending owners, reply after W acks, fail fast with `insufficient_replicas`, `timeout` after request timeout); verify cluster tests for "request to a non-replica", "quorum write with one replica down" and "all write with one replica down" error details
- [x] 7.3 Implement the read coordinator (fan-out to live replicas, reply after R, highest timestamp wins, tombstones count as versions) and background read repair; verify cluster tests for "one read with two replicas down", "quorum write then quorum read" through every node, "concurrent writes converge" and "stale replica is fixed by a read"
- [x] 7.4 Route the public KV API through the coordinator (including `acks` in responses and `503`/`504` errors); verify the group-4 API tests still pass against a 3-node cluster
- [x] 7.5 Add the causal-order test (overwrite through a replica whose clock is behind) using an injectable clock; verify it passes
- [x] 7.6 Write the replication section of `docs/architecture.md` (replicas, coordinator, R+W>N with a worked example, strict vs sloppy quorum, read repair, CAP trade-off); verify the worked example matches a test

## 8. Hinted handoff

- [x] 8.1 Implement the on-disk hint store (`hints/<target>.log`, CRC framing, creation time, per-target size cap, expiry after `max_hint_window`) and store hints for down or timed-out replicas without counting them towards the consistency level; verify unit tests for append/replay, size cap and expiry
- [x] 8.2 Implement the hint delivery loop for targets that are `up`, with deletion after acknowledgement; verify cluster tests for "missed write is delivered after recovery" (within 30 s) and "hints survive coordinator restart"
- [x] 8.3 Add the "delete while a replica is down" test (hint or repair removes the old value; quorum reads return not found) and write the hinted-handoff section of `docs/architecture.md`; verify the test passes

## 9. Anti-entropy repair and cleanup

- [x] 9.1 Implement leaf-hash computation over a token range (1,024 leaves, XOR of record digests, root hash) using `scan_range`; verify unit tests that identical data gives identical hashes and one changed key changes exactly one leaf
- [x] 9.2 Implement the repair exchange (compare roots, fetch leaf hashes, exchange records for differing leaves, apply highest timestamp on both sides) with transfer counters; verify tests for "identical replicas" (zero records transferred) and "one key differs" (under 1% of 10,000 records transferred)
- [x] 9.3 Implement the periodic repair scheduler (primary ranges only, one range at a time, pause between ranges, `interval = 0` disables) and `POST /v1/admin/repair` returning ranges compared and records transferred; verify tests for "lost hint is repaired", "manual repair" and "delete reaches a lagging replica"
- [x] 9.4 Implement cleanup (`POST /v1/admin/cleanup`) as a filtered full compaction that drops records outside the node's replica ranges; verify a cluster test where every key is still readable at `quorum` after cleanup on each node
- [x] 9.5 Add the startup warning when a node's last-seen time is older than `gc_grace`, write the anti-entropy section of `docs/architecture.md` and the "node was down longer than gc_grace: wipe and rejoin" runbook in `docs/operations.md`; verify a test for the warning

## 10. Topology changes

- [x] 10.1 Implement the `joining` state as pending owner (receives writes, not used for reads) and replace the bootstrap hook with streaming of future ranges from current replicas before gossiping `up`; verify the test "new node gets its data" (4th node holds every key it now replicates within 60 s) and that quorum reads return acknowledged writes throughout the join
- [x] 10.2 Implement decommission (`POST /v1/admin/decommission`: `leaving`, stream ranges to new owners, gossip `left`, exit 0); verify the "decommission a node" test with every key readable at `quorum` afterwards
- [x] 10.3 Implement removal of a dead member (`POST /v1/admin/remove/{node_id}`, refuse for `up` members with `400`, immediate repair of gained ranges); verify tests for "remove a live node" and "replace a dead node" (3 replicas per key after repair)
- [x] 10.4 Write the topology runbooks in `docs/operations.md` (add a node, decommission, remove a dead node, wait for repair before the next removal); verify each runbook step against the cluster test that covers it

## 11. Command-line client

- [x] 11.1 Implement `tidekv` global options (`--node`, `TIDEKV_NODE`, default `http://127.0.0.1:7070`) and `put` (including `-` for stdin), `get` (raw stdout) and `delete` with `--consistency` and exit codes 0/1/2; verify process tests for the round trip, missing key (exit 2) and unreachable node (exit 1 with the address)
- [x] 11.2 Implement `cluster status` (table and `--json`), `cluster repair`, `cluster cleanup`, `cluster decommission` and `cluster remove <node-id>`; verify a process test for the status table against a 3-node cluster
- [x] 11.3 Implement `bench` (ops, concurrency, value size, write ratio, consistency, multiple nodes) with hdrhistogram p50/p95/p99, throughput and error count; verify `tidekv bench --ops 10000 --concurrency 32 --write-ratio 1.0` against a local cluster prints those figures
- [x] 11.4 Document the CLI in `README.md` with examples; verify every example command runs as written

## 12. End-to-end checks and showcase

- [x] 12.1 Add `scripts/cluster.sh` (`up`, `down`, `kill <n>`, `restart <n>`, `status`, logs per node) for a 3-node local cluster from the release build; verify `up`, a put/get, `kill 3`, a quorum write, `restart 3` and a read from node 3 all work
- [x] 12.2 Add the chaos test (concurrent quorum writers, random node kills/restarts, final repair, every acknowledged write readable at `quorum`) as an ignored test; verify `cargo test -- --ignored chaos` passes three runs in a row
- [x] 12.3 Run the benchmarks (storage micro-benchmark and `tidekv bench` at `one`/`quorum`/`all` on the local cluster) and record the results with the machine spec in `docs/benchmarks.md`; verify the numbers come from this run
- [x] 12.4 Finish `README.md` with the architecture diagram, a 5-minute demo walkthrough (start cluster, write, kill a node, still read and write, restart, see hints and repair heal it), a design highlights list and links to the docs; verify the walkthrough runs end to end as written
- [x] 12.5 Run the full verification (`cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `scripts/check-dep-age.sh`) and check every spec scenario has a covering test, recording the scenario-to-test map in `docs/testing.md`; verify all commands pass and no scenario is unmapped

## Workflow follow-up

- Review the implementation against the specs (optionally with the OpenSpec verify workflow).
- Archive the change with the OpenSpec archive workflow so the specs move to `openspec/specs/`.
- Plan the next changes: Docker image and compose cluster, Kubernetes/Helm on kind, CI/CD pipeline, Prometheus metrics and Grafana dashboard.
