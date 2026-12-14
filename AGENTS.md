# AGENTS.md

Guidance for coding agents (and humans) working on TideDB: a distributed, Dynamo-style
key-value database in Rust. See CONTRIBUTING.md for the full workflow.

## Layout

- `crates/tidedb-types`: shared types (HLC timestamps, records, consistency levels, token ranges, API bodies)
- `crates/tidedb-storage`: single-node LSM storage engine (WAL, memtable, SSTables, bloom filters, compaction)
- `crates/tidedb-node`: cluster node library and the `tidedb-server` binary
- `crates/tidedb-cli`: the `tidedb` CLI and benchmark
- `deploy/`: docker compose, Helm chart, Prometheus alert rules, Grafana dashboard
- `openspec/`: specs (`openspec/specs/`) and change history (spec-driven workflow)
- `docs/`: architecture, operations, deployment, testing and benchmark docs

## Commands

The Rust toolchain is pinned in `rust-toolchain.toml`.

```bash
scripts/verify.sh                            # fmt, clippy, all tests, dependency age: run before committing
cargo test -p tidedb-node --test replication # one integration test file
TIDEDB_TEST_LOG=debug cargo test -p tidedb-node --test hints   # node logs in cluster tests
cargo test -p tidedb-node --test chaos -- --ignored --nocapture # chaos test (CHAOS_SEED, CHAOS_SECS)
scripts/check-monitoring.sh                  # dashboard/alerts only use exported metrics; chart copies in sync
scripts/check-image.sh tidedb:local          # image behaviour (after docker buildx build --load -t tidedb:local .)
scripts/check-compose.sh                     # docker compose stack + failure demo (~2 min)
scripts/k8s-e2e.sh                           # Helm chart end-to-end on kind (~3 min)
helm lint --strict deploy/helm/tidedb
```

Gate commits on the exit code of a command, not on grepped output.

## Rules

- Pin every direct dependency with `=` to a version published at least 7 days earlier, and run
  `scripts/check-dep-age.sh` after `cargo update` (pin offenders back with
  `cargo update -p <crate> --precise <version>`). Pin images by digest and actions by commit SHA.
- Explain database concepts in plain words in docs and module comments; the docs are written for
  readers new to databases.
- Plan behaviour changes as OpenSpec changes (`openspec/changes/<name>/`), keep
  `docs/testing.md` (scenario-to-test map) and `docs/operations.md` (config table, checked against
  `tidedb-server --help`) in sync, and archive the change when done.
- `deploy/prometheus/alerts.yml` and `deploy/grafana/dashboards/tidedb.json` are copied into
  `deploy/helm/tidedb/files/`; keep them identical.
- When editing with scripted replacements, assert that the old text exists: `cargo fmt` reflows
  code and silent no-op replacements are easy to miss.
- Tests: `fsync` is slow on macOS and contends across parallel tests; use `fsync: false` /
  `--unsafe-no-fsync` unless the test is about durability. Cluster tests use
  `tests/common/cluster.rs` (`TestCluster`) and wait with `eventually(deadline, ..)`, never sleeps.
- When a test guards an important guarantee, break the code on purpose once to confirm the test
  fails (see docs/testing.md, "Tests that were checked to catch bugs").
