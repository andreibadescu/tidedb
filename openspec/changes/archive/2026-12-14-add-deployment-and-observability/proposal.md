# Proposal

## Why

TideDB is a working distributed database. What employers hiring for DevOps will look at is
everything around it: can it be packaged, deployed, observed, upgraded, scaled and shipped
automatically and safely? This change adds that layer. Every piece must be runnable and
verifiable on a laptop with Docker, kind and Helm.

## What Changes

- **Prometheus metrics.** Every node serves `GET /metrics` in the Prometheus text format:
  - request rates, errors and latency histograms per operation
  - replica traffic and errors, hints, read repairs, repair progress, gossip
  - cluster membership as each node sees it
  - storage internals (SSTables, memtable, flushes, compactions, disk bytes)
- **Container image.** A multi-stage Dockerfile builds a small Debian-slim image. It contains
  both binaries, runs as a non-root user, is configured through `TIDEDB_*` environment
  variables, stores data in a volume, and has a built-in health check. Base images are pinned
  by digest.
- **CLI `health` command,** used by the image's health check and handy in scripts.
- **Local stack.** A docker compose file runs a 3-node cluster plus Prometheus (with alert
  rules) and Grafana (with a provisioned TideDB dashboard).
- **Monitoring as code.** A Grafana dashboard and Prometheus alert rules (node down, member
  down, error rate, latency, hint backlog, clock skew), each with a runbook entry.
- **Kubernetes Helm chart:**
  - a StatefulSet with stable network identities, a headless peer service (seeds resolve
    before pods are ready) and per-pod volumes
  - startup, liveness and readiness probes, a pre-stop delay, a PodDisruptionBudget and
    anti-affinity
  - a hardened security context, an optional NetworkPolicy (peer port only between TideDB
    pods), an optional ServiceMonitor and PrometheusRule, and a `helm test`
- **Safe scale-in on Kubernetes.** A decommissioned node that is restarted, which Kubernetes
  does until the pod is removed, stays idle (alive, not ready) instead of crash-looping or
  rejoining. A script decommissions the highest pods and then scales the StatefulSet down.
- **End-to-end test on kind.** A script builds the image, deploys the chart on a local kind
  cluster and checks:
  - reads and writes through the Service
  - recovery from a deleted pod
  - a rolling restart under load
  - scaling out to 4 and back in to 3
  - metrics being served
- **CI/CD (GitHub Actions):**
  - formatting, lints, tests and the dependency-age check
  - image build with a vulnerability scan (Trivy)
  - Helm lint, and the kind end-to-end test
  - publishing to GitHub Container Registry on `main` and version tags
  - a nightly chaos test

  Actions are pinned by commit SHA, and the workflow is linted locally with actionlint.

Out of scope: TLS and authentication, a Kubernetes operator, multi-arch release automation
beyond what buildx provides, managed cloud deployments (Terraform).

## Capabilities

### New Capabilities
- `metrics`: the Prometheus metrics endpoint: which metric families exist, their labels and meaning.
- `container-image`: how the TideDB image is built and behaves: contents, user, configuration, volume, health check, signals.
- `local-deployment`: the docker compose stack, with a 3-node cluster, Prometheus and Grafana.
- `monitoring`: the Grafana dashboard and Prometheus alert rules shipped with TideDB.
- `kubernetes-deployment`: the Helm chart: cluster formation, probes, disruption budget, security, scaling, rolling restarts and the end-to-end test.
- `ci-pipeline`: the automated checks, image publishing and scheduled chaos testing.

### Modified Capabilities
- `cli-client`: adds the `health` command.
- `cluster-membership`: adds a requirement that a decommissioned node that is restarted stays idle instead of trying to rejoin.

## Impact

- **Code:**
  - a metrics module and `/metrics` route in `tidedb-node`
  - counters in the coordinator, hints, repair and gossip
  - a disk-size statistic in `tidedb-storage`
  - a decommissioned flag in the node identity
  - the CLI `health` command
- **New files:**
  - `Dockerfile` and `.dockerignore`
  - under `deploy/`: compose, Prometheus, Grafana, Helm
  - `scripts/k8s-e2e.sh` and `scripts/k8s-scale-down.sh`
  - `.github/workflows/ci.yml`
  - `docs/deployment.md`
- **Dependencies:** no new Rust crates. Container images (rust, debian, prometheus, grafana)
  and GitHub Actions are pinned to releases at least 7 days old.
- **Systems:** local Docker, kind and Helm for verification. A GitHub repository with GHCR is
  needed to run the pipeline; no remote is configured yet.
