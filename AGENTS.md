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
cargo build --workspace
cargo test --workspace                       # full suite
cargo test -p tidekv-storage                 # one crate
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
CUTOFF=YYYY-MM-DD scripts/check-dep-age.sh   # dependency age rule (7 days); cached in target/
```

## Rules

- Pin every direct dependency with `=` to a version published at least 7 days earlier.
  After `cargo update`, run `scripts/check-dep-age.sh` and pin back offenders with
  `cargo update -p <crate> --precise <version>`.
- Explain database concepts in plain words in docs and module comments. The owner is new to databases.
- Docker, Kubernetes, CI and metrics are planned as later OpenSpec changes. Do not add them to the database change.
- Tests: on macOS, `fsync` (F_FULLFSYNC) is slow and contends across parallel tests. Use
  `SyncMode::Interval` in tests unless the test is about durability.
