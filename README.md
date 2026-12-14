# TideDB

[![CI](https://github.com/andreibadescu/tidedb/actions/workflows/ci.yml/badge.svg)](https://github.com/andreibadescu/tidedb/actions/workflows/ci.yml)

**A distributed, Dynamo-style key-value database written in Rust from scratch.** It uses the
same design as Amazon DynamoDB, Apache Cassandra and Riak:

- data partitioned over a hash ring
- replicated N times with tunable consistency
- kept in sync by gossip, hinted handoff, read repair and Merkle-tree anti-entropy
- stored in a crash-safe LSM-tree engine

```
                    clients (curl, the tidedb CLI, applications)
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

> **Status:** a learning and portfolio project that implements the real techniques end to end,
> with tests that crash and partition nodes. It is not meant for production: there is no
> authentication or TLS yet (see [SECURITY.md](SECURITY.md)).

## Highlights

| Area | What TideDB does | Read more |
|---|---|---|
| Storage | LSM tree: write-ahead log with **group commit**, memtable, SSTables with **bloom filters** and checksums, **size-tiered compaction**, crash recovery that ignores torn writes | [storage](docs/architecture.md#storage-engine-one-node) |
| Partitioning | **Consistent hashing** with 128 virtual nodes per node; adding a node moves only the keys it takes over | [partitioning](docs/architecture.md#partitioning-which-nodes-store-a-key) |
| Membership | **Gossip** (push-pull) with seed nodes, generation/version merge rules, local **failure detection** | [membership](docs/architecture.md#membership-who-is-in-the-cluster) |
| Replication | N copies (default 3), per-request consistency **`one` / `quorum` / `all`**, **strict quorum** so quorum reads see quorum writes | [replication](docs/architecture.md#replication-keeping-n-copies) |
| Conflicts | **Hybrid logical clocks** + last-write-wins; tombstones for deletes | [timestamps](docs/architecture.md#timestamps-and-last-write-wins) |
| Self-healing | **Hinted handoff**, **read repair**, **Merkle-tree anti-entropy** that sends only differing buckets | [hints](docs/architecture.md#hinted-handoff), [repair](docs/architecture.md#anti-entropy-repair) |
| Topology | New nodes **stream their data before serving reads**; **decommission** hands data over; dead nodes can be removed | [topology](docs/architecture.md#topology-changes) |
| Operations | Config by flags or `TIDEDB_*` env vars, **JSON logs**, liveness/readiness probes, graceful drain on SIGTERM, **Prometheus metrics** | [operations](docs/operations.md) |
| Deployment | **Docker image** (non-root, read-only, scanned), **docker compose** stack with **Prometheus alerts and a Grafana dashboard**, **Helm chart** (StatefulSet, PDB, NetworkPolicy, probes) tested end-to-end on **kind**, safe scale-in | [deployment](docs/deployment.md) |
| CI/CD | **GitHub Actions**: gates, Trivy scan, kind e2e, GHCR publishing with SBOM/provenance, nightly chaos; SHA-pinned actions | [CI/CD](docs/deployment.md#cicd) |
| Testing | Unit tests, a **model-based property test** of the storage engine, multi-node cluster tests that crash, partition and restart nodes, a **chaos test** | [testing](docs/testing.md) |

## Install

| How | Command |
|---|---|
| Container (amd64 and arm64) | `docker run -e TIDEDB_ADVERTISE=localhost:7071 -p 127.0.0.1:7070:7070 ghcr.io/andreibadescu/tidedb:0.1.1` |
| Kubernetes | `helm install tidedb deploy/helm/tidedb` (from a clone of this repository) |
| Local stack with monitoring | `cd deploy/compose && docker compose up -d --wait` |
| From source | `cargo build --release` (binaries in `target/release/`) |

## Quick start

You need Rust (the toolchain is pinned in `rust-toolchain.toml`; `rustup` installs it).

```bash
cargo build --release
scripts/cluster.sh up                 # 3 nodes: clients on 7070, 7080, 7090
export PATH="$PWD/target/release:$PATH"
tidedb put user:42 '{"name":"Ada"}'
tidedb get user:42
tidedb cluster status
scripts/cluster.sh down
```

## Run it in containers

Published image: `ghcr.io/andreibadescu/tidedb` for `linux/amd64` and `linux/arm64` (tags: version, `main`, `sha-<commit>`).

```bash
cd deploy/compose && docker compose up -d --build --wait
tidedb cluster status                 # 3 nodes on 127.0.0.1:7070 / 7080 / 7090
open http://127.0.0.1:3000            # Grafana: TideDB dashboard
open http://127.0.0.1:9090/alerts     # Prometheus: alert rules
docker compose down -v
```

On Kubernetes:

```bash
helm install tidedb deploy/helm/tidedb      # pulls ghcr.io/andreibadescu/tidedb
helm test tidedb
scripts/k8s-e2e.sh                    # full end-to-end test on a local kind cluster
```

See [docs/deployment.md](docs/deployment.md) for the image, the chart, scaling, metrics, alert
runbooks and the CI/CD pipeline.

## 5-minute demo: a node fails and the cluster heals itself

```bash
scripts/cluster.sh up
export PATH="$PWD/target/release:$PATH"

# Write through node 1, read through node 3: any node can answer for any key.
tidedb put user:42 '{"name":"Ada","lang":"Rust"}'
tidedb --node 127.0.0.1:7090 get user:42
# {"name":"Ada","lang":"Rust"}

# Crash node 2 (SIGKILL). After ~5 s the others mark it down.
scripts/cluster.sh kill 2
sleep 6 && tidedb cluster status
#    NODE ID   ADDRESS         PEER ADDRESS    STATUS  OWNS   GEN
# *  017fc7a2  127.0.0.1:7070  127.0.0.1:7071  up      33.6%  1
#    65394965  127.0.0.1:7080  127.0.0.1:7081  down    32.1%  1
#    91e6092e  127.0.0.1:7090  127.0.0.1:7091  up      34.3%  1

# Quorum (2 of 3) still works. "all" cannot, and says why.
tidedb put order:1 paid
# ok: timestamp 1797269597197.0.25151394 (2 replicas acknowledged)
tidedb put order:2 shipped --consistency all
# error: insufficient_replicas (503): write: 3 replicas required, 2 answered

# Bring node 2 back. The coordinator kept "hints" for it and delivers them.
scripts/cluster.sh start 2
sleep 11 && grep -h "delivered hints" .cluster/node*/log
# ... INFO node=017fc7a2 tidedb_node::coordinator: delivered hints hints=2 target=65394965
tidedb --node 127.0.0.1:7080 get order:1 --consistency one
# paid

# Anti-entropy repair confirms every replica is in sync.
tidedb cluster repair
# repair finished: 518 ranges compared, 518 already in sync, 0 records transferred, 0 errors

# Load test across all three nodes.
tidedb bench --ops 20000 --concurrency 64 --nodes 127.0.0.1:7070,127.0.0.1:7080,127.0.0.1:7090
scripts/cluster.sh down
```

`scripts/cluster.sh logs <n>` follows a node's log. `scripts/cluster.sh clean` deletes all
local cluster data.

## Command-line client

```
tidedb [--node http://127.0.0.1:7070] <command>
```

| Command | What it does |
|---|---|
| `tidedb put <key> <value>` | store a value; use `-` to read the value from stdin |
| `tidedb get <key>` | print the value to stdout; exit code 2 if the key does not exist |
| `tidedb delete <key>` | delete a key |
| `tidedb cluster status [--json]` | members, status and ring share, as seen by the target node (`*`) |
| `tidedb cluster repair` | run anti-entropy repair on the target node now |
| `tidedb cluster cleanup` | delete data the node no longer replicates (after adding nodes) |
| `tidedb cluster decommission` | hand the node's data over and remove it from the cluster |
| `tidedb cluster remove <node-id>` | remove a dead node (run against any live node) |
| `tidedb bench [--ops N] [--concurrency C] [--write-ratio R] [--value-size B] [--keys K] [--nodes a,b,c]` | load test with throughput and p50/p95/p99 latency |

Data commands take `--consistency one|quorum|all` (default `quorum`). The target node can also
be set with `TIDEDB_NODE`. Exit codes: `0` success, `1` error (including an unreachable node),
`2` key not found.

```bash
echo -n 'from a file or pipe' | tidedb put notes:1 -
tidedb get notes:1 --consistency one
tidedb --node 127.0.0.1:7080 delete notes:1 --consistency all
tidedb cluster status --json
```

## HTTP API

| Method and path | Purpose |
|---|---|
| `PUT /v1/kv/{key}?consistency=` | store the request body; returns `{"key","timestamp","acks"}` |
| `GET /v1/kv/{key}?consistency=` | raw value, timestamp in `X-TideDB-Timestamp`; `404` if missing |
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
- [docs/deployment.md](docs/deployment.md): container image, docker compose, Helm/Kubernetes, metrics reference, alert runbooks, CI/CD
- [docs/testing.md](docs/testing.md): test strategy, and which test covers which requirement
- [docs/benchmarks.md](docs/benchmarks.md): measured throughput and latency
- [openspec/](openspec/): the specification (requirements with scenarios) this was built from
- [CHANGELOG.md](CHANGELOG.md), [CONTRIBUTING.md](CONTRIBUTING.md), [SECURITY.md](SECURITY.md)

## Project layout

```
crates/
  tidedb-types/     timestamps, hybrid logical clock, records, consistency levels, API bodies
  tidedb-storage/   LSM storage engine (WAL, memtable, SSTables, bloom filters, compaction)
  tidedb-node/      membership, ring, coordinator, hints, repair, topology, HTTP APIs, tidedb-server
  tidedb-cli/       the tidedb CLI and load benchmark
deploy/             docker compose, Helm chart, Prometheus alert rules, Grafana dashboard
scripts/            local cluster, verification, image/compose/monitoring checks, kind e2e, scale-down
.github/workflows/  CI/CD pipeline
Dockerfile          container image
docs/               architecture, operations, deployment, testing, benchmarks
openspec/           specs and change history
```

## Development

```bash
cargo test --workspace                          # unit, property and cluster tests (~30 s)
cargo test -p tidedb-node --test chaos -- --ignored   # chaos test: random crashes under load
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
scripts/check-dep-age.sh                        # every dependency at least 7 days old
scripts/check-image.sh                          # image: non-root, read-only, health, graceful stop, size
scripts/check-compose.sh                        # compose stack + failure demo + alert
scripts/k8s-e2e.sh                              # Helm chart on kind: failures, rolling restart, scaling
```

## Roadmap

- TLS between nodes and for clients, and authentication
- A Kubernetes operator that automates decommissioning on scale-in

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
