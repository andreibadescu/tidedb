# AGENTS.md

TideDB: a distributed, Dynamo-style key-value database in Rust (Cargo workspace).

## Layout

- `crates/tidedb-types`: shared types (HLC timestamps, records, consistency levels, token ranges, API bodies)
- `crates/tidedb-storage`: single-node LSM storage engine (WAL, memtable, SSTables, bloom filters, compaction)
- `crates/tidedb-node`: cluster node library and the `tidedb-server` binary
- `crates/tidedb-cli`: the `tidedb` CLI and benchmark
- `openspec/`: specs and planned changes (OpenSpec, spec-driven workflow)
- `docs/`: architecture, operations, benchmarks and testing docs

## Commands

Rust is installed through rustup; run `source "$HOME/.cargo/env"` first if `cargo` is not on PATH.
The toolchain is pinned in `rust-toolchain.toml`.

```bash
scripts/verify.sh                            # fmt, clippy, all tests, dependency age: run before committing
cargo test --workspace                       # full suite (~30 s)
cargo test -p tidedb-node --test replication # one integration test file
TIDEDB_TEST_LOG=debug cargo test -p tidedb-node --test hints   # show node logs in cluster tests
cargo test -p tidedb-node --test chaos -- --ignored --nocapture # chaos test (CHAOS_SEED, CHAOS_SECS)
CUTOFF=YYYY-MM-DD scripts/check-dep-age.sh   # dependency age rule (7 days); cached in target/
scripts/cluster.sh up|status|kill N|start N|down|clean   # local 3-node cluster (release build)
docker buildx build --load -t tidedb:local .  # container image (buildx and compose plugins are in ~/.docker/cli-plugins)
scripts/check-image.sh tidedb:local          # image behaviour checks
scripts/check-compose.sh                     # docker compose stack + failure demo (~2 min)
scripts/check-monitoring.sh                  # dashboard/alerts only use exported metrics; chart copies in sync
scripts/k8s-e2e.sh [--keep]                  # Helm chart end-to-end on kind (~3 min)
helm lint --strict deploy/helm/tidedb
docker run --rm -v "$PWD:/repo" -w /repo rhysd/actionlint@sha256:b1934ee5f1c509618f2508e6eb47ee0d3520686341fec936f3b79331f9315667
```

Docker runs in a small Colima VM (2 CPUs, 2 GB). The first image build takes ~3 minutes.

Gate commits on the test exit code (`cargo test ... > log; echo $?`), not on grepped output.

## Rules

- Pin every direct dependency with `=` to a version published at least 7 days earlier.
  After `cargo update`, run `scripts/check-dep-age.sh` and pin back offenders with
  `cargo update -p <crate> --precise <version>`.
- Explain database concepts in plain words in docs and module comments. The owner is new to databases.
- Pin container images by digest and GitHub Actions by commit SHA (7-day rule applies).
- `deploy/prometheus/alerts.yml` and `deploy/grafana/dashboards/tidedb.json` are copied into
  `deploy/helm/tidedb/files/`; keep them identical (`scripts/check-monitoring.sh` checks).
- When editing files with scripted replacements, assert that the old text exists: `cargo fmt`
  reflows code, and silent no-op replacements have caused real mistakes here.
- Tests: on macOS, `fsync` (F_FULLFSYNC) is slow and contends across parallel tests. Use
  `fsync: false` / `--unsafe-no-fsync` in tests unless the test is about durability.
- Cluster tests use `tests/common/cluster.rs` (`TestCluster`): crash/stop/restart/partition nodes,
  `eventually(deadline, ..)` instead of sleeps.
- When a test guards an important guarantee, break the code on purpose once to confirm the
  test fails (see docs/testing.md, "Tests that were checked to catch bugs").
- Keep `docs/testing.md` (scenario-to-test map) and `docs/operations.md` (config table, checked
  by a test against `tidedb-server --help`) in sync with the code.
