# Design

## Context

The database is complete and specified in `openspec/specs/`. Most of what Kubernetes and
Prometheus need is already there:

- every setting is a flag or a `TIDEDB_*` environment variable
- separate client (7070) and peer (7071) ports
- liveness and readiness probes
- JSON logs
- graceful shutdown on SIGTERM
- a stable node identity in the data directory

Constraints:

- **Local only.** Everything is verified on this machine. Docker runs in a small VM (2 CPUs,
  2 GB RAM). kind and Helm are installed. There is no GitHub remote, so the CI workflow can
  only be linted locally, not run.
- **Pinning.** Images, actions and tools must be at least 7 days old and pinned by digest or
  commit SHA.
- **Plain words.** As before, decisions are explained in plain words.

## Goals / Non-Goals

**Goals:**
- One command each for a local stack (`docker compose up`) and a Kubernetes deployment
  (`helm install`). Both have dashboards and alerts.
- A Kubernetes setup that survives the realistic events: pod deletion, node drain, rolling
  restart, scale out and scale in. An end-to-end script proves it on kind.
- A CI pipeline a team could adopt as is.

**Non-Goals:**
- A Kubernetes operator (custom controller) that automates decommissioning. A script and a
  documented procedure are enough here, and are easier to explain.
- TLS and authentication between nodes and clients. They are a separate change.
- Cloud-specific manifests (EKS/GKE load balancers, Terraform).

## Decisions

### 1. Metrics: a small built-in registry, no new crate

- **In plain words:** Prometheus pulls ("scrapes") a plain-text page of numbers from each node
  every few seconds:
  - *counters* only go up (requests served)
  - *gauges* go up and down (members down)
  - *histograms* count observations into buckets, from which percentiles are computed
- **Choice:** a `metrics` module with atomic counters, labelled counter families and fixed-bucket
  histograms, rendered in text format 0.0.4.
- **Why:** it is about 200 lines, adds no dependency, and shows the format is understood.
- **Alternative:** `prometheus-client` (the official crate). It is a good choice for a bigger
  codebase, but its generics and registry setup are more code to explain than the registry
  itself.
- **Read on scrape, not on every update:** storage, membership and hint gauges are computed
  when `/metrics` is requested. This keeps the request path untouched.
- **Port:** `/metrics` lives on the client port. Prometheus does not need to reach the peer
  port, which keeps the NetworkPolicy strict.
- **Latency buckets:** 0.5 ms to 10 s. That covers in-memory reads (sub-millisecond) and
  durable writes on slow disks (tens of milliseconds) up to the request timeout.

### 2. Image: multi-stage on Debian slim, cache mounts, non-root

- **Build stage:** `rust:1.100.0-slim-trixie`, matching `rust-toolchain.toml` so rustup
  downloads nothing. It runs `cargo build --release --locked` with BuildKit cache mounts for
  the cargo registry and `target/`, so rebuilds only compile what changed. Locally the cache
  mounts persist. In CI, buildx uses the GitHub Actions cache.
- **Runtime stage:** `debian:trixie-<date>-slim` with a `tidedb` user (UID/GID 10001) and
  `/var/lib/tidedb` as the volume.
- **Why not distroless?** It would be smaller and has no shell, but its images report a build
  date of 1970, so the 7-day rule cannot be checked. Debian's dated tags can be checked. Both
  are pinned by digest. A shell in the image also helps debugging.
- **Health check:** `tidedb --node 127.0.0.1:7070 health`. The image already ships the CLI, so
  it needs no `curl`. Kubernetes ignores Docker health checks and uses its own probes.
- **Defaults:** `TIDEDB_LISTEN=0.0.0.0:7070`, `TIDEDB_PEER_LISTEN=0.0.0.0:7071`,
  `TIDEDB_LOG_FORMAT=json`, `TIDEDB_DATA_DIR=/var/lib/tidedb`. `TIDEDB_ADVERTISE` is
  deliberately not defaulted. The node already refuses to start with a wildcard peer address
  and no advertise address, so a misconfiguration fails loudly instead of advertising
  `0.0.0.0`.

### 3. Compose: three nodes, Prometheus, Grafana

- **Nodes:** services `tidedb-1..3`, each advertising its service name
  (`tidedb-1:7071` and so on), with `tidedb-1` as the seed.
- **Host ports:** 7070, 7080 and 7090, the same as `scripts/cluster.sh`, so every CLI example
  works against either.
- **Prometheus:** scrapes the three nodes every 5 s and loads the alert rules.
- **Grafana:** anonymous viewer access, with a provisioned data source and dashboard.

### 4. Kubernetes: StatefulSet with a headless peer service

**In plain words:** a StatefulSet gives each pod a fixed name (`tidedb-0`, `tidedb-1`, ...), a
fixed DNS name and its own disk that follows it across restarts. That matches TideDB: a node's
identity lives in its data directory.

| Concern | Choice and reason |
|---|---|
| Peer DNS | Headless Service `<release>-peer` with `publishNotReadyAddresses: true`. Pods are not ready until they have joined, so without this the seed would not resolve during startup and nothing could join. |
| Advertise | `$(POD_NAME).<release>-peer.<ns>.svc.cluster.local:7071` via the downward API, and the same for the client address shown in cluster status. |
| Seeds | Pod 0's peer DNS name. Pod 0 sees itself in the seed list and starts a new cluster. The others join through it. A restarted pod 0 learns the cluster back through gossip from the others. |
| Start order | `podManagementPolicy: Parallel`. Pods start together, and non-seeds retry until the seed answers (already supported). This is faster than `OrderedReady` and does not wait on readiness. |
| Probes | `startupProbe` and `livenessProbe` on `/health/live`, `readinessProbe` on `/health/ready`. A node recovering a large write-ahead log is not killed, because liveness passes during recovery. |
| Termination | `preStop` sleep of 5 s (native `sleep` action, Kubernetes 1.30+), so Services drop the pod before the node stops accepting connections. The grace period is 30 s, which covers the 5 s pre-stop plus the 10 s drain plus the flush. |
| Disruptions | PodDisruptionBudget `maxUnavailable: 1`, so a node drain never takes two replicas of a key down at once. RF 3 with quorum tolerates exactly one missing replica. |
| Placement | Soft pod anti-affinity on `kubernetes.io/hostname`, to spread replicas across machines when there are enough. |
| Security | `runAsNonRoot`, UID/GID 10001, `fsGroup`, read-only root filesystem, no privilege escalation, `capabilities.drop: [ALL]`, `seccompProfile: RuntimeDefault`. |
| Network | Optional NetworkPolicy. The peer port is open only to pods of the same release. The client port is open to everyone, or to a configured selector. |
| Monitoring | `prometheus.io/*` pod annotations, plus an optional ServiceMonitor and PrometheusRule for the Prometheus Operator. |
| Upgrades | `updateStrategy: RollingUpdate`, one pod at a time from the highest ordinal down, waiting for readiness. Hints and repair catch up the restarted pod. |

### 5. Scaling in: decommission first, then scale

- **The problem:** when a StatefulSet scales down, Kubernetes just deletes the highest pod. To
  TideDB that looks like a crash, not a planned leave. The node stays in the ring as `down`, and
  its data has one copy fewer until someone removes it. A pre-stop hook cannot help, because it
  cannot tell "scaling down" from "rolling restart".
- **Choice:** `scripts/k8s-scale-down.sh <release> <replicas>`. For each pod above the target,
  from the highest down, it runs `tidedb cluster decommission` inside the pod and waits until
  the other nodes see it as `left`. Then it scales the StatefulSet with `kubectl scale`, which
  also works on a Helm-managed release; the next `helm upgrade` must use the new count.
- **The restart problem:** after decommissioning, the process exits and Kubernetes restarts the
  container until the scale-down removes the pod. Previously the restart would be refused by
  the seed and crash-loop. Now:
  - the node records `decommissioned: true` in `node.json` when it leaves
  - on startup with that flag, it serves liveness (`200`) and readiness (`503`) and logs a
    warning, but never joins
- **Alternative:** an operator (custom controller) that watches replica counts. That is the
  production answer, but far more code, and out of scope.

### 6. End-to-end test on kind

`scripts/k8s-e2e.sh` (idempotent, with flags to reuse or keep the cluster):

1. Create a kind cluster, build the image and load it into kind.
2. Install the chart, then run `helm test`.
3. Run a long-lived client pod from the same image, and use the CLI inside the cluster.
4. Check cluster status (3 up), and a put/get through the Service.
5. Delete a pod while writing. Every write must be acknowledged, the pod must return, and it
   must hold the writes.
6. Start a background benchmark, then `kubectl rollout restart`. The rollout must complete.
   Report the benchmark's error count, and verify a set of acknowledged writes.
7. Scale to 4 and wait for 4 up. Run the scale-down script to 3, and expect 3 up and 1 left,
   with the data still readable.
8. Port-forward and scrape `/metrics`.

### 7. CI: one workflow, five jobs

| Job | Trigger | Steps |
|---|---|---|
| `check` | PR, push | `cargo fmt --check`, clippy `-D warnings`, `cargo test --workspace`, dependency-age check with `CUTOFF` = date of the last `Cargo.lock` change |
| `image` | PR, push | buildx build (GHA cache), Trivy scan (`CRITICAL,HIGH`, `ignore-unfixed`, fail), push to GHCR only on `main` and `v*` tags, tags from `docker/metadata-action` |
| `helm` | PR, push | `helm lint --strict`, render with every optional feature enabled |
| `e2e` | PR, push | build image, `helm/kind-action`, `scripts/k8s-e2e.sh --reuse-cluster` |
| `chaos` | nightly cron, manual | chaos test with `CHAOS_SECS=120` |

- **Pinning:** every action is pinned to a commit SHA with the version in a comment.
  Permissions are `contents: read` by default, and `packages: write` only for the image job.
- **Linting:** the workflow is linted with `actionlint`, run from its Docker image, pinned by
  digest.

## Risks / Trade-offs

- **[The 2 GB Docker VM may run out of memory compiling]** → Builds use cache mounts, so later
  builds are incremental. If the first build fails, limit jobs with `CARGO_BUILD_JOBS=1`
  through a build arg.
- **[A rolling restart can fail requests on connections a terminating pod closes]** → The
  pre-stop delay removes the pod from Services first. The remaining errors are measured and
  reported, not hidden. Client retries are the standard fix and are documented.
- **[`kubectl scale` makes the Helm release drift]** → The script prints the `helm upgrade
  --set replicaCount=N` to run next. Documented.
- **[CI cannot be run here]** → Every CI step calls a script or command that is verified
  locally (`scripts/verify.sh`, `scripts/k8s-e2e.sh`, `docker build`, `helm lint`), and the
  workflow passes actionlint.
- **[Hand-rolled metrics can drift from the format]** → `promtool check metrics` (from the
  pinned Prometheus image) validates real output in the verification steps.

## Migration Plan

This is additive. The only on-disk change is a new optional `decommissioned` field in
`node.json`. Older files without it read as `false`, through a serde default.

## Open Questions

- GitHub repository name and owner for GHCR. The workflow derives it from
  `github.repository`, so no change is needed when a remote is added.
