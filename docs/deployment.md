# Deploying and running TideKV

How TideKV is packaged, deployed, monitored and shipped:

| What | Where | Verified by |
|---|---|---|
| Container image | `Dockerfile` | build, run checks and Trivy scan below |
| Local stack: 3 nodes, Prometheus, Grafana | `deploy/compose/` | `docker compose up` checks below |
| Grafana dashboard | `deploy/grafana/` | `scripts/check-monitoring.sh` |
| Alert rules | `deploy/prometheus/alerts.yml` | `promtool check rules`, failure demo |
| Helm chart | `deploy/helm/tidekv/` | `helm lint --strict`, `scripts/k8s-e2e.sh` on kind |
| Safe scale-in | `scripts/k8s-scale-down.sh` | `scripts/k8s-e2e.sh` |
| CI/CD | `.github/workflows/ci.yml` | `actionlint`; every step runs a command verified locally |

For node configuration, see [operations.md](operations.md). For how the database works, see
[architecture.md](architecture.md).

## Container image

```bash
docker buildx build --load -t tidekv:local .
docker run -d --name tidekv -p 127.0.0.1:7070:7070 \
  -e TIDEKV_ADVERTISE=tidekv:7071 -v tidekv-data:/var/lib/tidekv tidekv:local
tidekv health && tidekv put hello world
```

**Build:**

- Two stages. The build stage (`rust:1.100.0-slim-trixie`) compiles the release binaries with
  the pinned toolchain and `--locked` dependencies. BuildKit cache mounts keep the cargo
  registry and compiled dependencies between builds.
- The runtime stage (`debian:trixie-…-slim`) holds only `tidekv-server` and `tidekv`, plus
  Debian's security updates.
- Both base images are pinned by digest.
- On machines with little memory, pass `--build-arg CARGO_BUILD_JOBS=1`.

**Runtime:**

- Runs as UID/GID 10001 and works with `--read-only`. Data lives in the volume
  `/var/lib/tidekv`.
- Defaults: listen on `0.0.0.0:7070` (clients) and `0.0.0.0:7071` (peers), JSON logs.
- `TIDEKV_ADVERTISE` must be set. The node refuses to start without it rather than
  advertise an address peers cannot reach.
- Every other setting is a `TIDEKV_*` variable (see the configuration reference).
- The health check runs `tidekv health`. `docker stop` drains, flushes and exits with code 0.

**Size:** 113 MB unpacked (Debian slim is most of it), 45 MB compressed. The two binaries
together are 7.8 MB.

**Checks run on 2026-12-14:**

| Check | Result |
|---|---|
| Start without `TIDEKV_ADVERTISE` | exit 1: `--peer-listen 0.0.0.0:7071 is a wildcard address; set --advertise ...` |
| `--read-only --cap-drop ALL --security-opt no-new-privileges`, volume mounted | `healthy`; `id` gives `uid=10001(tidekv)` |
| Write, `docker stop`, new container on the same volume | exit code 0; log ends with `shutdown complete`; the value is readable from the new container |
| Trivy 0.77.0, `--severity CRITICAL,HIGH --ignore-unfixed` | first run: 7 HIGH in Debian packages (glibc, OpenSSL, zstd) → added `apt-get upgrade` → **0** |

## Local stack with docker compose

```bash
cd deploy/compose
docker compose up -d --build --wait     # 3 nodes + Prometheus + Grafana
tidekv cluster status                    # node 1 on 127.0.0.1:7070; nodes 2 and 3 on 7080, 7090
open http://127.0.0.1:3000               # Grafana: TideKV dashboard, anonymous viewer
open http://127.0.0.1:9090/alerts        # Prometheus: targets and alert rules
docker compose down -v                   # stop and delete all data
```

Ports are bound to `127.0.0.1` only. The nodes run with a read-only root filesystem, all
capabilities dropped and `no-new-privileges`.

**Failure demo** (recorded on 2026-12-14):

```bash
tidekv bench --ops 400000 --concurrency 8 --write-ratio 0.3 --nodes 127.0.0.1:7070,127.0.0.1:7090 &
docker compose stop tidekv-2
tidekv put during-outage "still works" -c quorum     # ok (2 replicas acknowledged)
# after ~1 min, Prometheus: TideKVNodeDown firing for tidekv-2:7070; hints pending: 119,491
docker compose start tidekv-2
# hints pending back to 0 within ~20 s; tidekv --node 127.0.0.1:7080 get during-outage -> still works
# bench: 400,000 requests, 0 errors, p99 4.2 ms
```

## Kubernetes with Helm

```bash
helm install tidekv deploy/helm/tidekv --set image.repository=ghcr.io/<owner>/tidekv --set image.tag=<version>
kubectl rollout status statefulset/tidekv
kubectl exec tidekv-0 -- tidekv cluster status
kubectl port-forward svc/tidekv 7070:7070    # then use the tidekv CLI locally
helm test tidekv                             # put/get/delete through the Service
```

### How the chart works

| Piece | Why |
|---|---|
| **StatefulSet** | Each pod (`tidekv-0`, `tidekv-1`, …) keeps its name, DNS name and volume across restarts. A TideKV node's identity lives in its data directory, so this matches. |
| **Headless peer Service** `tidekv-peer` with `publishNotReadyAddresses` | Gives every pod a DNS name: `tidekv-N.tidekv-peer.<ns>.svc.cluster.local`. Pods are not ready until they have joined, so without this the seed would not resolve while the cluster forms. |
| **Advertise and seeds** | Each pod advertises its DNS name. `TIDEKV_SEEDS` is pod 0's name. Pod 0 finds itself in the list and starts the cluster; the others join through it. |
| **`podManagementPolicy: Parallel`** | All pods start at once; non-seeds retry until pod 0 answers. |
| **Probes** | Startup and liveness use `/health/live`, which passes while storage recovers, so a long log replay is not killed. Readiness uses `/health/ready`. |
| **`preStop` sleep (5 s)** | The pod leaves the Service endpoints before the node stops accepting connections. |
| **PodDisruptionBudget** `maxUnavailable: 1` | A node drain never takes two replicas of a key down at once. With replication factor 3, quorum tolerates exactly one. |
| **Security** | Non-root UID 10001, `fsGroup`, read-only root filesystem, no privilege escalation, all capabilities dropped, `RuntimeDefault` seccomp. |
| **NetworkPolicy** (optional) | The peer port only accepts TideKV pods of the same release. The client port is open to everyone, or to `networkPolicy.clientFrom`. |
| **Monitoring** | `prometheus.io/*` pod annotations. Optional ServiceMonitor, PrometheusRule (the alert rules below) and Grafana dashboard ConfigMap (`grafana_dashboard: "1"`). |
| **Volumes** | `persistentVolumeClaimRetentionPolicy: Retain`. Deleting the release or scaling with `kubectl` keeps the data; the scale-down script deletes volumes of decommissioned pods. |

Main values (see `values.yaml` for all): `replicaCount`, `image.*`, `cluster.replicationFactor`,
`cluster.vnodes`, `config.*` (WAL sync, timeouts, repair interval, grace period),
`persistence.*`, `resources`, `antiAffinity` (`soft`, `hard` or `none`), `networkPolicy.*`,
`serviceMonitor.*`, `prometheusRule.*` and `grafanaDashboard.*`.

### Upgrades

```bash
helm upgrade tidekv deploy/helm/tidekv --reuse-values --set image.tag=<new>
```

The StatefulSet replaces one pod at a time, from the highest ordinal down, and waits for each to
be ready. While a pod restarts, the other two replicas serve quorum, and hints and repair catch
it up.

### Scaling

- **Out:**

  ```bash
  helm upgrade tidekv deploy/helm/tidekv --reuse-values --set replicaCount=4
  ```

  The new pod streams its share of the data before it reports ready.
- **In:**

  ```bash
  scripts/k8s-scale-down.sh tidekv 3 -n <namespace>
  helm upgrade tidekv deploy/helm/tidekv --reuse-values --set replicaCount=3
  ```

  Never just lower the replica count. Kubernetes would delete the highest pods, which TideKV
  treats as node failures: their data would be one copy short until someone removed them. The
  script does it properly:
  1. For each pod above the target, it runs `tidekv cluster decommission` in that pod, which
     hands its data to the new owners.
  2. It waits until pod 0 sees the node as `left`.
  3. It scales the StatefulSet down and deletes the removed pods' volumes, so a later scale-out
     starts them as fresh nodes.

  A decommissioned pod that Kubernetes restarts before it is removed stays alive but not ready,
  instead of crash-looping.

### Uninstall

```bash
helm uninstall tidekv
kubectl delete pvc -l app.kubernetes.io/instance=tidekv    # deletes all data
```

### End-to-end test on kind

`scripts/k8s-e2e.sh` (`--keep` leaves the cluster running; CI uses `--reuse-cluster
--skip-build`) runs these steps:

1. Create a kind cluster, then build the image and load it.
2. Install the chart with the NetworkPolicy on, then run `helm test`.
3. Start an in-cluster client pod, then check cluster status and a put/get through the Service.
4. Delete `tidekv-1` while writing at quorum. Every write must succeed, the hints must drain,
   and every write must be readable.
5. Run a `kubectl rollout restart` while a writer and a benchmark run. Nothing acknowledged may
   be lost.
6. Scale out to 4, then in to 3 with the script. Expect 3 `up` and 1 `left`, with the data
   still readable.
7. Check `/metrics` on every pod.

Run on 2026-12-14 (kind v0.33.0, Kubernetes v1.37.0, one node, Docker VM with 2 CPUs and
2 GB), passed in 142 s:

| Step | Result |
|---|---|
| Install + `helm test` | 3 pods ready 8 s after install; round trip at `all` ok |
| Delete a pod while writing | 300 writes, **0 failed**; 33 hints delivered to the recreated pod; all 300 readable |
| Rolling restart under load | 2,273 writes during the rollout, **0 failed, 0 lost** |
| Scale out to 4 | 4 members `up`, ring shares about 24–26% each |
| Scale in to 3 | decommission handed over 760 records; 3 `up`, 1 `left`; all data readable |
| Metrics | `tidekv_cluster_members{status="up"}` is 3 on each of the 3 pods |

A second run on a fresh cluster with the final image (after the security-update fix) also
passed, in 139 s: 300/300 writes during the pod deletion, 2,796 writes during the rolling
restart with 0 failed and 0 lost, and scale out and in passed.

## Metrics reference

Every node serves `GET /metrics` on its client port, in the Prometheus text format (version
0.0.4). The format is checked with `promtool check metrics`.

| Metric | Type | Labels | Meaning |
|---|---|---|---|
| `tidekv_requests_total` | counter | `op` (put/get/delete), `status` (ok or error code) | client requests this node coordinated |
| `tidekv_request_duration_seconds` | histogram | `op` | latency of those requests (0.5 ms … 10 s buckets) |
| `tidekv_replica_requests_total` | counter | `kind` (write/read), `result` (ok/error) | requests to replicas, including this node |
| `tidekv_hints_stored_total` | counter | | hints stored for unreachable replicas |
| `tidekv_hints_delivered_total` | counter | | hints delivered after the replica came back |
| `tidekv_hints_dropped_total` | counter | | hints dropped (expired or hint file full) |
| `tidekv_hints_pending` | gauge | | hints waiting for delivery |
| `tidekv_read_repairs_total` | counter | | stale replicas fixed by read repair |
| `tidekv_repair_ranges_compared_total` | counter | | (range, peer) pairs compared by anti-entropy |
| `tidekv_repair_records_transferred_total` | counter | | records copied by anti-entropy |
| `tidekv_gossip_rounds_total` | counter | | gossip rounds |
| `tidekv_clock_drift_warnings_total` | counter | | received timestamps further ahead than `--max-clock-drift-ms` |
| `tidekv_cluster_members` | gauge | `status` (up/down/joining/leaving/left) | members by status, as this node sees them |
| `tidekv_ring_share_ratio` | gauge | | share of the ring this node is primary for (0–1) |
| `tidekv_ready` | gauge | | 1 when ready to serve |
| `tidekv_node_info` | gauge | `node_id`, `cluster`, `version` | always 1 |
| `tidekv_process_start_time_seconds` | gauge | | process start time (Unix seconds) |
| `tidekv_storage_sstables` | gauge | | live SSTables |
| `tidekv_storage_memtable_bytes` | gauge | | bytes in the active memtable |
| `tidekv_storage_disk_bytes` | gauge | | total size of live SSTables |
| `tidekv_storage_flushes_total` | counter | | memtable flushes |
| `tidekv_storage_compactions_total` | counter | | compactions |
| `tidekv_storage_bloom_skips_total` | counter | | SSTable lookups skipped by bloom filters |
| `tidekv_storage_sstable_reads_total` | counter | | SSTable lookups that read a block |
| `tidekv_storage_tombstones_purged_total` | counter | | tombstones purged after the grace period |

Useful queries:

```promql
sum by (op) (rate(tidekv_requests_total[1m]))                                        # traffic
histogram_quantile(0.99, sum by (le, op) (rate(tidekv_request_duration_seconds_bucket[5m])))  # p99
max(tidekv_cluster_members{status="down"})                                           # anyone down?
```

## Alerts and runbooks

The rules live in `deploy/prometheus/alerts.yml`. Compose loads them, and the chart ships them as
an optional PrometheusRule. Every alert links to the matching section below.

### Runbook: TideKVNodeDown

Prometheus cannot scrape a node for 1 minute (critical).

- **Impact:** with replication factor 3, quorum still works with one node down. A second node
  down makes some keys unavailable at quorum.
- **Check:**
  - `docker compose ps` or `kubectl get pods -l app.kubernetes.io/name=tidekv`
  - the node's logs
  - `kubectl describe pod` for OOM kills or scheduling problems
- **Fix:** restart the node. It recovers from its write-ahead log and hints catch it up. If its
  disk is lost for good, follow *Remove a dead node* in operations.md.

### Runbook: TideKVMemberDown

A node sees a peer as down for 2 minutes (warning). Often this fires together with
TideKVNodeDown. If it fires alone, the peer is reachable by Prometheus but not by other nodes.

- **Check:** the network between nodes. Port 7071 must be open between all nodes; look at
  NetworkPolicies and firewalls. Also run `tidekv cluster status` on several nodes.
- **Fix:** restore peer connectivity. Hints accumulate in the meantime (see
  TideKVHintBacklog).

### Runbook: TideKVNotReady

A node has been running but not ready for 5 minutes (warning).

- **Check the logs for the cause:**
  - `waiting for a seed node to answer`: the seed is unreachable or misconfigured
    (`TIDEKV_SEEDS`, DNS).
  - `refused this node`: a cluster name, replication factor or vnodes mismatch, or the node was
    removed.
  - `was decommissioned`: expected until its pod is removed. Finish the scale-down.
- **Fix:** correct the configuration, or wipe and rejoin a removed node.

### Runbook: TideKVHighErrorRate

More than 5% of requests fail with server-side errors for 5 minutes (critical).

- **Check:** which status dominates: `sum by (status) (rate(tidekv_requests_total[5m]))`.
  - `insufficient_replicas`: too many nodes down for the consistency level.
  - `timeout`: nodes overloaded or slow disks.
  - `internal`: look at the logs.
- **Fix:** bring nodes back. Clients that can accept weaker guarantees can use `one`. Add capacity
  if the cluster is overloaded.

### Runbook: TideKVHighLatency

The p99 latency of an operation stays above 500 ms for 10 minutes (warning).

- **Check:**
  - disk latency: durable writes wait for fsync
  - CPU throttling: `resources.limits`
  - compactions: `tidekv_storage_compactions_total`, `tidekv_storage_sstables`
  - a slow or flapping peer: replica errors
- **Fix:** give the nodes faster disks or more CPU, or add nodes. If the business accepts
  losing the last 100 ms of writes in a power cut, use `--wal-sync interval`.

### Runbook: TideKVHintBacklog

More than 1,000 hints are pending and still growing after 15 minutes (warning). A replica has
been unreachable for a long time.

- **Check:** which node the hints target. Look for `hint delivery failed` in the logs of the
  node holding them.
- **Fix:** bring the target back. If it is gone for good, remove it: its hints are then dropped,
  and repair restores the replicas. Hints older than `--max-hint-window-secs` are dropped
  anyway; run `tidekv cluster repair` once the node is back.

### Runbook: TideKVClockDrift

A node received timestamps more than `--max-clock-drift-ms` ahead of its clock (warning).

- **Impact:** last-write-wins trusts timestamps. A node whose clock runs ahead wins conflicts it
  should lose.
- **Check:** NTP or chrony on every host (`timedatectl`, `chronyc tracking`). Find the node
  whose clock is ahead.
- **Fix:** fix time synchronization. No data repair is needed. The hybrid logical clocks keep
  ordering consistent; the risk is only that writes from the fast node win.

## CI/CD

`.github/workflows/ci.yml`:

| Job | Runs on | What it does |
|---|---|---|
| `check` | PRs, pushes | `cargo fmt --check`, clippy `-D warnings`, `cargo test --workspace`, dependency-age check against the date of the last `Cargo.lock` change, `scripts/check-monitoring.sh` |
| `helm` | PRs, pushes | `helm lint --strict`, render with every option, assert the security settings |
| `image` | PRs, pushes | build (GitHub Actions cache), Trivy scan that fails on fixable critical/high findings, then on `main` and `v*` tags push to `ghcr.io/<owner>/tidekv` with SBOM and provenance attestations |
| `e2e` | PRs, pushes | build the image, create a kind cluster (pinned node image), run `scripts/k8s-e2e.sh --reuse-cluster --skip-build`, dump pods and logs on failure |
| `chaos` | nightly 03:17 UTC, manual | `cargo test --release -p tidekv-node --test chaos -- --ignored` with `CHAOS_SECS=120` (the log prints the seed) |

**Supply chain:**

- Every action is pinned to a 40-character commit SHA, with its version in a comment.
- The default token permission is `contents: read`; only the image job gets `packages: write`.
- Tool versions (kind, its node image, Helm, Trivy) are pinned, and all were released at least
  7 days before adoption.
- The workflow passes `actionlint` (run from its pinned Docker image, including shellcheck):

```bash
docker run --rm -v "$PWD:/repo" -w /repo rhysd/actionlint@sha256:b1934ee5f1c509618f2508e6eb47ee0d3520686341fec936f3b79331f9315667
```

**Enabling it:**

1. Push the repository to GitHub. The workflow runs on the first push.
2. Images go to `ghcr.io/<owner>/tidekv` (tags `sha-<commit>`, `main`, `<version>`).
3. Make the package public, or add an `imagePullSecrets` entry to the Helm values.
4. Tag a release with `git tag v0.1.0 && git push --tags`.

**Every job's commands run locally:**

| Job | Local command |
|---|---|
| `check` | `scripts/verify.sh` |
| `helm` | `helm lint --strict deploy/helm/tidekv` |
| `image` | `docker buildx build .` plus the Trivy command above |
| `e2e` | `scripts/k8s-e2e.sh` |
| `chaos` | `cargo test -p tidekv-node --test chaos -- --ignored` |
