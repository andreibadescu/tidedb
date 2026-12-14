# Changelog

All notable changes to TideDB. The format follows [Keep a Changelog](https://keepachangelog.com/)
and the project uses [semantic versioning](https://semver.org/).

## [0.1.1] - 2026-12-14

### Changed

- Container images are published for `linux/amd64` and `linux/arm64` (Apple Silicon, Graviton).
  The build cross-compiles Rust on the build machine instead of emulating it.

## [0.1.0] - 2026-12-14

First release.

### Added

- **Database:** LSM storage engine (write-ahead log with group commit, SSTables with bloom filters,
  size-tiered compaction, crash recovery), consistent hashing with virtual nodes, gossip
  membership with failure detection, replication with `one`/`quorum`/`all` consistency,
  hybrid logical clocks with last-write-wins, hinted handoff, read repair, Merkle-tree
  anti-entropy repair, streaming joins, decommission and dead-node removal.
- **Interfaces:** HTTP API, `tidedb` CLI with a load benchmark, Prometheus metrics.
- **Operations:** container image, docker compose stack with Prometheus alerts and a Grafana
  dashboard, Helm chart with safe scale-in, CI/CD pipeline with image scanning, a kind
  end-to-end test and a nightly chaos test.

[0.1.1]: https://github.com/andreibadescu/tidedb/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/andreibadescu/tidedb/releases/tag/v0.1.0
