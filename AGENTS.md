# AGENTS.md

TideKV: a distributed, Dynamo-style key-value database in Rust (Cargo workspace).

## Layout

- `crates/tidekv-types`: shared types (HLC timestamps, records, consistency levels, token ranges, API bodies)
- `crates/tidekv-storage`: single-node LSM storage engine (WAL, memtable, SSTables, bloom filters, compaction)
- `crates/tidekv-node`: cluster node library and the `tidekv-server` binary
- `crates/tidekv-cli`: the `tidekv` CLI and benchmark
- `openspec/`: specs and planned changes (OpenSpec, spec-driven workflow)
- `docs/`: architecture, operations, benchmarks and testing docs

## Commands

Rust is installed through rustup; run `source "$HOME/.cargo/env"` first if `cargo` is not on PATH.
The toolchain is pinned in `rust-toolchain.toml`.

```bash
scripts/verify.sh                            # fmt, clippy, all tests, dependency age: run before committing
cargo test --workspace                       # full suite (~30 s)
cargo test -p tidekv-node --test replication # one integration test file
TIDEKV_TEST_LOG=debug cargo test -p tidekv-node --test hints   # show node logs in cluster tests
cargo test -p tidekv-node --test chaos -- --ignored --nocapture # chaos test (CHAOS_SEED, CHAOS_SECS)
CUTOFF=YYYY-MM-DD scripts/check-dep-age.sh   # dependency age rule (7 days); cached in target/
scripts/cluster.sh up|status|kill N|start N|down|clean   # local 3-node cluster (release build)
```

Gate commits on the test exit code (`cargo test ... > log; echo $?`), not on grepped output.

## Rules

- Pin every direct dependency with `=` to a version published at least 7 days earlier.
  After `cargo update`, run `scripts/check-dep-age.sh` and pin back offenders with
  `cargo update -p <crate> --precise <version>`.
- Explain database concepts in plain words in docs and module comments. The owner is new to databases.
- Docker, Kubernetes, CI and metrics are planned as later OpenSpec changes. Do not add them to the database change.
- Tests: on macOS, `fsync` (F_FULLFSYNC) is slow and contends across parallel tests. Use
  `fsync: false` / `--unsafe-no-fsync` in tests unless the test is about durability.
- Cluster tests use `tests/common/cluster.rs` (`TestCluster`): crash/stop/restart/partition nodes,
  `eventually(deadline, ..)` instead of sleeps.
- When a test guards an important guarantee, break the code on purpose once to confirm the
  test fails (see docs/testing.md, "Tests that were checked to catch bugs").
- Keep `docs/testing.md` (scenario-to-test map) and `docs/operations.md` (config table, checked
  by a test against `tidekv-server --help`) in sync with the code.
