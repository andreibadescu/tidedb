# TideKV

**A distributed, Dynamo-style key-value database written in Rust from scratch.** It uses the
same design as Amazon DynamoDB, Apache Cassandra and Riak:

- data partitioned over a hash ring
- replicated N times with tunable consistency
- kept in sync by gossip, hinted handoff, read repair and Merkle-tree anti-entropy
- stored in a crash-safe LSM-tree engine

```
                    clients (curl, the tidekv CLI, applications)
                                    │  HTTP :7070
          ┌─────────────────────────┼─────────────────────────┐
          ▼                         ▼                         ▼
   ┌─────────────┐           ┌─────────────┐           ┌─────────────┐
   │   node A    │◄─────────►│   node B    │◄─────────►│   node C    │
   │ coordinator │ peer API  │ coordinator │ peer API  │ coordinator │
   │ gossip      │  :7071    │ gossip      │           │ gossip      │
   │ hints       │ (gossip,  │ hints       │           │ hints       │
   │ repair      │ replicas, │ repair      │           │ repair      │
   │ LSM storage │  repair)  │ LSM storage │           │ LSM storage │
   └─────────────┘           └─────────────┘           └─────────────┘
```

Every node runs the same binary and none is in charge. Kill any node and the cluster keeps
accepting reads and writes. When the node returns, the others catch it up automatically.

## Highlights

| Area | What TideKV does | Read more |
|---|---|---|
| Storage | LSM tree: write-ahead log with **group commit**, memtable, SSTables with **bloom filters** and checksums, **size-tiered compaction**, crash recovery that ignores torn writes | [storage](docs/architecture.md#storage-engine-one-node) |
| Partitioning | **Consistent hashing** with 128 virtual nodes per node; adding a node moves only the keys it takes over | [partitioning](docs/architecture.md#partitioning-which-nodes-store-a-key) |
| Membership | **Gossip** (push-pull) with seed nodes, generation/version merge rules, local **failure detection** | [membership](docs/architecture.md#membership-who-is-in-the-cluster) |
| Replication | N copies (default 3), per-request consistency **`one` / `quorum` / `all`**, **strict quorum** so quorum reads see quorum writes | [replication](docs/architecture.md#replication-keeping-n-copies) |
| Conflicts | **Hybrid logical clocks** + last-write-wins; tombstones for deletes | [timestamps](docs/architecture.md#timestamps-and-last-write-wins) |
| Self-healing | **Hinted handoff**, **read repair**, **Merkle-tree anti-entropy** that sends only differing buckets | [hints](docs/architecture.md#hinted-handoff), [repair](docs/architecture.md#anti-entropy-repair) |
| Topology | New nodes **stream their data before serving reads**; **decommission** hands data over; dead nodes can be removed | [topology](docs/architecture.md#topology-changes) |
| Operations | Config by flags or `TIDEKV_*` env vars, **JSON logs**, liveness/readiness probes, graceful drain on SIGTERM | [operations](docs/operations.md) |
| Testing | Unit tests, a **model-based property test** of the storage engine, multi-node cluster tests that crash, partition and restart nodes, a **chaos test** | [testing](docs/testing.md) |

## Quick start

You need Rust (the toolchain is pinned in `rust-toolchain.toml`; `rustup` installs it).

```bash
cargo build --release
scripts/cluster.sh up                 # 3 nodes: clients on 7070, 7080, 7090
export PATH="$PWD/target/release:$PATH"
tidekv put user:42 '{"name":"Ada"}'
tidekv get user:42
tidekv cluster status
scripts/cluster.sh down
```

## 5-minute demo: a node fails and the cluster heals itself

```bash
scripts/cluster.sh up
export PATH="$PWD/target/release:$PATH"

# Write through node 1, read through node 3: any node can answer for any key.
tidekv put user:42 '{"name":"Ada","lang":"Rust"}'
tidekv --node 127.0.0.1:7090 get user:42
# {"name":"Ada","lang":"Rust"}

# Crash node 2 (SIGKILL). After ~5 s the others mark it down.
scripts/cluster.sh kill 2
sleep 6 && tidekv cluster status
#    NODE ID   ADDRESS         PEER ADDRESS    STATUS  OWNS   GEN
# *  017fc7a2  127.0.0.1:7070  127.0.0.1:7071  up      33.6%  1
#    65394965  127.0.0.1:7080  127.0.0.1:7081  down    32.1%  1
#    91e6092e  127.0.0.1:7090  127.0.0.1:7091  up      34.3%  1

# Quorum (2 of 3) still works. "all" cannot, and says why.
tidekv put order:1 paid
# ok: timestamp 1797269597197.0.25151394 (2 replicas acknowledged)
tidekv put order:2 shipped --consistency all
# error: insufficient_replicas (503): write: 3 replicas required, 2 answered

# Bring node 2 back. The coordinator kept "hints" for it and delivers them.
scripts/cluster.sh start 2
sleep 11 && grep -h "delivered hints" .cluster/node*/log
# ... INFO node=017fc7a2 tidekv_node::coordinator: delivered hints hints=2 target=65394965
tidekv --node 127.0.0.1:7080 get order:1 --consistency one
# paid

# Anti-entropy repair confirms every replica is in sync.
tidekv cluster repair
# repair finished: 518 ranges compared, 518 already in sync, 0 records transferred, 0 errors

# Load test across all three nodes.
tidekv bench --ops 20000 --concurrency 64 --nodes 127.0.0.1:7070,127.0.0.1:7080,127.0.0.1:7090
scripts/cluster.sh down
```

`scripts/cluster.sh logs <n>` follows a node's log. `scripts/cluster.sh clean` deletes all
local cluster data.

## Command-line client

```
tidekv [--node http://127.0.0.1:7070] <command>
```

| Command | What it does |
|---|---|
| `tidekv put <key> <value>` | store a value; use `-` to read the value from stdin |
| `tidekv get <key>` | print the value to stdout; exit code 2 if the key does not exist |
| `tidekv delete <key>` | delete a key |
| `tidekv cluster status [--json]` | members, status and ring share, as seen by the target node (`*`) |
| `tidekv cluster repair` | run anti-entropy repair on the target node now |
| `tidekv cluster cleanup` | delete data the node no longer replicates (after adding nodes) |
| `tidekv cluster decommission` | hand the node's data over and remove it from the cluster |
| `tidekv cluster remove <node-id>` | remove a dead node (run against any live node) |
| `tidekv bench [--ops N] [--concurrency C] [--write-ratio R] [--value-size B] [--keys K] [--nodes a,b,c]` | load test with throughput and p50/p95/p99 latency |

Data commands take `--consistency one|quorum|all` (default `quorum`). The target node can also
be set with `TIDEKV_NODE`. Exit codes: `0` success, `1` error (including an unreachable node),
`2` key not found.

```bash
echo -n 'from a file or pipe' | tidekv put notes:1 -
tidekv get notes:1 --consistency one
tidekv --node 127.0.0.1:7080 delete notes:1 --consistency all
tidekv cluster status --json
```

## HTTP API

| Method and path | Purpose |
|---|---|
| `PUT /v1/kv/{key}?consistency=` | store the request body; returns `{"key","timestamp","acks"}` |
| `GET /v1/kv/{key}?consistency=` | raw value, timestamp in `X-TideKV-Timestamp`; `404` if missing |
| `DELETE /v1/kv/{key}?consistency=` | delete (writes a tombstone) |
| `GET /v1/cluster` | members, status, ring shares |
| `POST /v1/admin/repair` · `cleanup` · `decommission` · `remove/{node_id}` | maintenance |
| `GET /health/live` · `GET /health/ready` | liveness and readiness probes |

Errors are JSON, `{"error":{"code":"...","message":"..."}}`, with codes `invalid_request` (400),
`not_found` (404), `too_large` (413), `insufficient_replicas` (503), `unavailable` (503),
`timeout` (504) and `internal` (500). Keys are up to 1 KiB and values up to 1 MiB.

## Documentation

- [docs/architecture.md](docs/architecture.md): how it works and why, explained from first principles
- [docs/operations.md](docs/operations.md): configuration reference, health checks, logs and runbooks (add, decommission and remove nodes, repair, cleanup)
- [docs/testing.md](docs/testing.md): test strategy, and which test covers which requirement
- [docs/benchmarks.md](docs/benchmarks.md): measured throughput and latency
- [openspec/](openspec/): the specification (requirements with scenarios) this was built from

## Project layout

```
crates/
  tidekv-types/     timestamps, hybrid logical clock, records, consistency levels, API bodies
  tidekv-storage/   LSM storage engine (WAL, memtable, SSTables, bloom filters, compaction)
  tidekv-node/      membership, ring, coordinator, hints, repair, topology, HTTP APIs, tidekv-server
  tidekv-cli/       the tidekv CLI and load benchmark
scripts/            local cluster, dependency age check
docs/               architecture, operations, testing, benchmarks
openspec/           specs and change history
```

## Development

```bash
cargo test --workspace                          # unit, property and cluster tests (~30 s)
cargo test -p tidekv-node --test chaos -- --ignored   # chaos test: random crashes under load
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
scripts/check-dep-age.sh                        # every dependency at least 7 days old
```

## Roadmap

The database itself is complete. Planned next, as separate OpenSpec changes:

- Docker image and docker-compose cluster
- Kubernetes StatefulSet and Helm chart, tested on kind
- CI/CD pipeline (lint, test, image build and scan, chaos test in CI)
- Prometheus metrics and a Grafana dashboard
- TLS and authentication

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
