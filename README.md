# TideDB

[![CI](https://github.com/andreibadescu/tidedb/actions/workflows/ci.yml/badge.svg)](https://github.com/andreibadescu/tidedb/actions/workflows/ci.yml)

**A distributed, leaderless key-value database written in Rust from scratch.** Every node runs
the same code and any node can serve any request:

- data partitioned over a consistent-hash ring
- replicated N times, with quorum reads and writes and per-request consistency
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
> with tests that crash and partition nodes. It is not meant for production, though traffic can
> be encrypted with TLS and clients authenticated with tokens (see [SECURITY.md](SECURITY.md)).

## Highlights

| Area | What TideDB does | Read more |
|---|---|---|
| Storage | LSM tree: write-ahead log with **group commit**, memtable, SSTables with **bloom filters** and checksums, **size-tiered compaction**, crash recovery that ignores torn writes | [storage](docs/architecture.md#storage-engine-one-node) |
| Partitioning | **Consistent hashing** with 128 virtual nodes per node; adding a node moves only the keys it takes over; **zone-aware replicas** put each key's copies in different racks or availability zones, so losing a zone keeps every key at `quorum`; **regions** each keep their own number of copies (`eu-west=3,us-east=2`) | [partitioning](docs/architecture.md#partitioning-which-nodes-store-a-key), [zones](docs/operations.md#zones), [regions](docs/operations.md#regions) |
| Membership | **Gossip** (push-pull) with seed nodes, generation/version merge rules, local **failure detection** | [membership](docs/architecture.md#membership-who-is-in-the-cluster) |
| Replication | N copies (default 3), per-request consistency **`one` / `quorum` / `all` / `local_quorum`** (a majority in the coordinator's region only), **strict quorum** so quorum reads see quorum writes | [replication](docs/architecture.md#replication-keeping-n-copies) |
| Conflicts | **Hybrid logical clocks** + last-write-wins; tombstones for deletes | [timestamps](docs/architecture.md#timestamps-and-last-write-wins) |
| Self-healing | **Hinted handoff**, **read repair**, **Merkle-tree anti-entropy** that sends only differing buckets | [hints](docs/architecture.md#hinted-handoff), [repair](docs/architecture.md#anti-entropy-repair) |
| Topology | New nodes **stream their data before serving reads**; **decommission** hands data over; dead nodes can be removed | [topology](docs/architecture.md#topology-changes) |
| Scans | **Paged scans in token order** over the whole ring, merged from as many replicas as the consistency level needs, with a cursor that survives nodes joining and leaving; `tidedb scan` exports every key | [scans](docs/architecture.md#paged-scans-listing-every-key) |
| Backups | **Snapshots** from a flush and hard links, `tidedb cluster snapshot` to a directory or **S3-compatible storage** (Signature Version 4), **restore** into a cluster of any size that reads every key back | [backups](docs/operations.md#backups-and-restore) |
| Operations | Config by flags or `TIDEDB_*` env vars, **JSON logs**, liveness/readiness probes, graceful drain on SIGTERM, **Prometheus metrics** | [operations](docs/operations.md) |
| Security | **TLS** for clients and **mutual TLS** between nodes; **token authentication** with roles (monitor, read, write, admin), stored as hashes and revocable without a restart | [TLS](docs/operations.md#tls), [authentication](docs/operations.md#authentication) |
| Deployment | **Docker image** (non-root, read-only, scanned), **docker compose** stack with **Prometheus alerts and a Grafana dashboard**, **Helm chart** (StatefulSet, PDB, NetworkPolicy, probes) tested end-to-end on **kind**, and a **Kubernetes operator** that decommissions nodes before scale-in removes their pods | [deployment](docs/deployment.md) |
| CI/CD | **GitHub Actions**: gates, Trivy scan, kind e2e, GHCR publishing with SBOM/provenance, nightly chaos; SHA-pinned actions | [CI/CD](docs/deployment.md#cicd) |
| Testing | Unit tests, a **model-based property test** of the storage engine, multi-node cluster tests that crash, partition and restart nodes, a **chaos test** | [testing](docs/testing.md) |

## Install

| How | Command |
|---|---|
| Container (amd64 and arm64) | `docker run -e TIDEDB_ADVERTISE=localhost:7071 -p 127.0.0.1:7070:7070 ghcr.io/andreibadescu/tidedb:0.2.0` |
| Kubernetes | `helm install tidedb deploy/helm/tidedb` (from a clone of this repository) |
| Local stack with monitoring | `cd deploy/compose && docker compose up -d --wait` |
| From source | `scripts/dev cargo build --release` (in the development container; see [Development](#development)) |

## Quick start

You need Git and a Docker engine (Colima on macOS). Everything else runs in the development
container, so open a shell in it first:

```bash
scripts/dev                           # a shell in the development container
cargo build --release -p tidedb-node -p tidedb-cli
scripts/cluster.sh up                 # 3 nodes: clients on 7070, 7080, 7090
export PATH="$CARGO_TARGET_DIR/release:$PATH"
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
scripts/vm-check k8s                  # full end-to-end test on kind, in a disposable test VM
```

With `--set operator.enabled=true`, lowering `replicaCount` later is safe: the operator
decommissions nodes before their pods are removed. The image contains `tidedb-operator` from
0.2.0 on.

```bash
helm upgrade tidedb deploy/helm/tidedb --reuse-values --set replicaCount=4   # with the operator: out
helm upgrade tidedb deploy/helm/tidedb --reuse-values --set replicaCount=3   # and safely back in
kubectl get tidedbcluster tidedb
```

See [docs/deployment.md](docs/deployment.md) for the image, the chart, scaling, metrics, alert
runbooks and the CI/CD pipeline.

## 5-minute demo: a node fails and the cluster heals itself

Run it in a development container shell (`scripts/dev`), after the build in the quick start.

```bash
scripts/cluster.sh up
export PATH="$CARGO_TARGET_DIR/release:$PATH"

# Write through node 1, read through node 3: any node can answer for any key.
tidedb put user:42 '{"name":"Ada","lang":"Rust"}'
tidedb --node 127.0.0.1:7090 get user:42
# {"name":"Ada","lang":"Rust"}

# Crash node 2 (SIGKILL). After ~5 s the others mark it down.
scripts/cluster.sh kill 2
sleep 6 && tidedb cluster status
#    NODE ID   ADDRESS         PEER ADDRESS    REGION  ZONE  STATUS  OWNS   GEN
# *  017fc7a2  127.0.0.1:7070  127.0.0.1:7071  -       -     up      33.6%  1
#    65394965  127.0.0.1:7080  127.0.0.1:7081  -       -     down    32.1%  1
#    91e6092e  127.0.0.1:7090  127.0.0.1:7091  -       -     up      34.3%  1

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
tidedb [--node http://127.0.0.1:7070] [--ca-cert ca.crt] [--token-file my.token] <command>
```

| Command | What it does |
|---|---|
| `tidedb put <key> <value>` | store a value; use `-` to read the value from stdin |
| `tidedb get <key>` | print the value to stdout; exit code 2 if the key does not exist |
| `tidedb delete <key>` | delete a key |
| `tidedb scan [--keys-only] [--limit N] [--cursor C]` | print every key, one JSON line each (value in base64), in token order; on failure prints the cursor to resume from |
| `tidedb cluster status [--json]` | members, status and ring share, as seen by the target node (`*`) |
| `tidedb cluster repair` | run anti-entropy repair on the target node now |
| `tidedb cluster cleanup` | delete data the node no longer replicates (after adding nodes) |
| `tidedb cluster decommission` | hand the node's data over and remove it from the cluster |
| `tidedb cluster remove <node-id>` | remove a dead node (run against any live node) |
| `tidedb cluster snapshot --to DIR\|s3://BUCKET/PREFIX [--name N] [--keep]` | back up every node to a directory or object storage |
| `tidedb restore --from DIR\|s3://... [--verify-only\|--no-verify]` | load a backup into the target node's cluster and read every key back |
| `tidedb bench [--ops N] [--concurrency C] [--write-ratio R] [--value-size B] [--keys K] [--nodes a,b,c]` | load test with throughput and p50/p95/p99 latency |
| `tidedb certs ca --out DIR` | create a CA for TLS (`ca.crt`, `ca.key`) |
| `tidedb certs node --ca DIR --out DIR --name NAME --host H...` | create a node certificate signed by that CA |
| `tidedb token create --name NAME --role ROLE --out FILE` | create a token for nodes with `--auth-tokens`; prints its token file line |
| `tidedb metrics` | print the node's Prometheus metrics |

Data commands take `--consistency one|quorum|all|local_quorum` (default `quorum`). The target
node can also be set with `TIDEDB_NODE`; an `https://` address uses TLS, trusting the system's CA
certificates plus `--ca-cert` (`TIDEDB_CA_CERT`). Nodes started with `--auth-tokens` need a token:
from `--token-file` (`TIDEDB_TOKEN_FILE`) or `TIDEDB_TOKEN` (see
[Authentication](docs/operations.md#authentication)). Exit codes: `0` success, `1` error
(including an unreachable node or a refused token), `2` key not found.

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
| `GET /v1/scan?cursor=&limit=&consistency=&values=` | one page of every key in token order: `{"records":[{"key","value","timestamp"}],"next"}`, values in base64, `next` is `null` at the end ([exporting](docs/operations.md#exporting-every-key)) |
| `GET /v1/cluster` | members, status, ring shares |
| `POST /v1/admin/repair` · `cleanup` · `decommission` · `remove/{node_id}` | maintenance |
| `POST` · `GET /v1/admin/snapshots`, `GET` · `DELETE /v1/admin/snapshots/{name}[/{file}]`, `POST /v1/admin/load` | snapshots and restore ([backups](docs/operations.md#backups-and-restore)) |
| `GET /health/live` · `GET /health/ready` | liveness and readiness probes |

Errors are JSON, `{"error":{"code":"...","message":"..."}}`, with codes `invalid_request` (400),
`not_found` (404), `conflict` (409), `too_large` (413), `insufficient_replicas` (503), `unavailable` (503),
`timeout` (504) and `internal` (500). Keys are up to 1 KiB and values up to 1 MiB.

## Documentation

- [docs/architecture.md](docs/architecture.md): how it works and why, explained from first principles
- [docs/operations.md](docs/operations.md): configuration reference, TLS, health checks, logs, backups, exporting every key and runbooks (back up and restore, add, decommission and remove nodes, repair, cleanup, certificate rotation)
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
  tidedb-operator/  the Kubernetes operator: scales a TideDBCluster, decommissioning before scale-in
deploy/             docker compose, Helm chart, Prometheus alert rules, Grafana dashboard
scripts/            development container, local cluster, image/compose/monitoring checks, kind e2e, scale-down
tools/dev/          the development container image (Dockerfile, pinned tool downloads)
check, flow, quality  every project check (./check) and the gate for planned changes (./flow)
.github/workflows/  CI/CD pipeline
Dockerfile          container image
docs/               architecture, operations, deployment, testing, benchmarks
openspec/           specs and change history
```

## Development

Nothing is installed on the workstation beyond Git and a Docker engine (Colima on macOS).
`scripts/dev` runs every development command in a container built from `tools/dev/`, with the
Rust toolchain and every tool pinned by digest or checksum. It runs as a non-root user with no
Linux capabilities and no network unless `--net` is given; the checkout is writable and its
`.git` read-only, and the only other mount is the owner's `PREFERENCES.md`, read-only, when
`starter.preferencesFile` is set. Commits are made and signed on the workstation.

```bash
scripts/dev --net cargo fetch --locked          # download crates (the only step that needs network)
scripts/dev ./check                             # fmt, clippy, shell/Dockerfile/chart/workflow lints, specs, build, all tests
scripts/dev cargo test -p tidedb-node --test replication   # one test file
scripts/dev cargo test -p tidedb-node --test chaos -- --ignored   # chaos test: random crashes under load
scripts/dev --net ./check security              # also: every dependency 7+ days old, licences and advisories, Trivy scans
scripts/dev                                     # a shell in the container
scripts/check-image.sh tidedb:local             # image behaviour (after docker buildx build --load -t tidedb:local .)
scripts/dev ./flow NAME ready REVIEWED_SHA      # verify a reviewed OpenSpec change before archiving it
```

The compose stack check (`scripts/check-compose.sh`) and the kind end-to-end test
(`scripts/k8s-e2e.sh`) need several nodes and privileged containers, so they run in a separate,
disposable Colima VM (`tidedb-test`: 4 CPUs, 6 GiB, no folders shared from the workstation). It
holds the machine-wide test-VM lock (`~/p/stack/.locks/test-vm`) while it exists:

```bash
scripts/vm-check compose                        # build the image, create the VM, run the compose check, delete the VM
scripts/vm-check k8s                            # the same with the kind end-to-end test
scripts/vm-check k8s-secure                     # the kind end-to-end test with TLS, tokens and the operator
scripts/vm-check backup                         # back up to an S3-compatible server and restore (`all` runs all four)
scripts/vm delete                               # clean up after --keep or an interrupted run
```

## Roadmap

Possible next steps, roughly in order of value. Each behaviour change would be planned as an
OpenSpec change first.

- **Release 0.3.0.** The unreleased work (zones, regions and `local_quorum`, paged scans, backups
  and restore, the remembered member list) is on `main` and tested; a signed `v0.3.0` tag would
  publish a versioned image, so the chart and the docs need not point at `main`.
- **Zones from node labels without the race.** Kubernetes copies the topology labels onto a pod
  only when it is bound, so a pod bound before its node is labelled pins an empty zone (see
  [docs/deployment.md](docs/deployment.md#zones-and-regions-in-the-chart)). An opt-in setting
  that makes a node refuse to start without a zone or region would turn that into a pod that
  retries until it has them, instead of a node in the wrong place.
- **Regions, further.** Changing the per-region list of a running cluster, streaming from the
  nearest region when a node joins, and limits on bandwidth between regions.
- **One StatefulSet per zone in the Helm chart**, so pods of an existing release can be moved to
  zones without a new release.
- **Small hardening.** Warn once, not every gossip round, when the data directory cannot be
  synced after writing `members.json`; tell a truncated trailing message field apart from a
  missing one; leave members that have left out of the warning about 0.2 nodes.
- **Operations.** Backup schedules in the operator (a CronJob does it today), metrics and leader
  election for the operator, node certificates reloaded without a restart, and rolling upgrades
  of the on-disk format (each data directory already records its format version, so a node could
  read the old format while writing the new one).

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
