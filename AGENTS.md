# AGENTS.md

Guidance for coding agents (and humans) working on TideDB: a distributed, leaderless
key-value database in Rust (consistent hashing, replication with quorum reads and writes). See CONTRIBUTING.md for the full workflow.

## Layout

- `crates/tidedb-types`: shared types (HLC timestamps, records, consistency levels, token ranges, API bodies)
- `crates/tidedb-storage`: single-node LSM storage engine (WAL, memtable, SSTables, bloom filters, compaction)
- `crates/tidedb-node`: cluster node library and the `tidedb-server` binary
- `crates/tidedb-cli`: the `tidedb` CLI and benchmark
- `crates/tidedb-operator`: the Kubernetes operator (`tidedb-operator`) that decommissions nodes on scale-in
- `deploy/`: docker compose, Helm chart, Prometheus alert rules, Grafana dashboard
- `openspec/`: specs (`openspec/specs/`) and change history (spec-driven workflow)
- `docs/`: architecture, operations, deployment, testing and benchmark docs

## Commands

Develop only inside the development container (`scripts/dev`); never run cargo, Helm or other
build tools on the workstation, and never install them there. The container has no network
unless `--net` is given, mounts `.git` read-only, and uses 2 CPUs and `CARGO_BUILD_JOBS=2`
because the Colima VM is shared with other projects. Commit and sign on the workstation.

```bash
scripts/dev --net cargo fetch --locked       # after changing dependencies (the only step with network)
scripts/dev ./check                          # every check: run before committing
scripts/dev ./check style                    # formatting and lints only, while working
scripts/dev --net ./check security           # also the dependency-age rule, cargo-deny (deny.toml) and Trivy scans
scripts/dev cargo test -p tidedb-node --test replication   # one integration test file
scripts/dev cargo test -p tidedb-node --test scan          # paged scans across replicas
scripts/dev cargo test -p tidedb-node --test zones         # zone-aware replicas
scripts/dev cargo test -p tidedb-node --test regions       # regions and local_quorum
TIDEDB_TEST_LOG=debug scripts/dev cargo test -p tidedb-node --test hints   # node logs in cluster tests
scripts/dev cargo test -p tidedb-node --test chaos -- --ignored --nocapture # chaos (CHAOS_SEED, CHAOS_SECS)
scripts/check-image.sh tidedb:local          # image behaviour (after docker buildx build --load -t tidedb:local .)
scripts/dev ./flow NAME ready REVIEWED_SHA   # gate for a reviewed planned change, before archiving
```

`scripts/check-compose.sh`, `scripts/k8s-e2e.sh` and `scripts/check-backup.sh` need several nodes
(and kind privileged containers), so they run only in the disposable test VM: `scripts/vm-check
compose | k8s | k8s-secure | backup | all` takes the shared test-VM lock, creates the VM (4 CPUs, 6 GiB, no shares), runs them and
deletes it (with its data disk). If the lock is taken, do other work and retry later; never remove another project's lock.
Run `scripts/vm delete` after `--keep` or an interrupted run. Gate commits on the exit code of a
command, not on grepped output.

## Rules

- Pin every direct dependency with `=` to a version published at least 7 days earlier, and run
  `scripts/dev --net ./check security` after `scripts/dev --net cargo update` (pin offenders back
  with `cargo update -p <crate> --precise <version>`). It also runs cargo-deny: a new licence or an
  ignored advisory needs a line with a reason in `deny.toml`. Pin images by multi-architecture index
  digest, tools by SHA-256 and actions by commit SHA; new tools and images must be 7+ days old.
- Explain database concepts in plain words in docs and module comments; the docs are written for
  readers new to databases.
- Plan behaviour changes as OpenSpec changes (`openspec/changes/<name>/`), keep
  `docs/testing.md` (scenario-to-test map) and `docs/operations.md` (config table, checked against
  `tidedb-server --help`) in sync. Record one `- PASS | scenario | check | observation` row per
  scenario under `## Evidence` in the change's `tasks.md`, get an independent review of the
  committed change, run `./flow` for the reviewed SHA, then archive the change in its own commit.
- `deploy/prometheus/alerts.yml` and `deploy/grafana/dashboards/tidedb.json` are copied into
  `deploy/helm/tidedb/files/`; keep them identical.
- When editing with scripted replacements, assert that the old text exists: `cargo fmt` reflows
  code and silent no-op replacements are easy to miss.
- Tests: `fsync` is slow on macOS and contends across parallel tests; use `fsync: false` /
  `--unsafe-no-fsync` unless the test is about durability. Cluster tests use
  `tests/common/cluster.rs` (`TestCluster`) and wait with `eventually(deadline, ..)`, never sleeps.
- When a test guards an important guarantee, break the code on purpose once to confirm the test
  fails (see docs/testing.md, "Tests that were checked to catch bugs").
