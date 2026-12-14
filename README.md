# TideKV

A distributed, Dynamo-style key-value database written in Rust: the design behind
Amazon DynamoDB, Apache Cassandra and Riak, built from scratch.

> Status: under construction. See `openspec/changes/build-distributed-kv-store/tasks.md` for progress.

## Build and test

```bash
cargo build --workspace            # debug build
cargo build --release              # optimized binaries in target/release/
cargo test --workspace             # all unit and integration tests
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
scripts/check-dep-age.sh           # every crate in Cargo.lock is at least 7 days old
```

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
