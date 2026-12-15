# Changelog

All notable changes to TideDB. The format follows [Keep a Changelog](https://keepachangelog.com/)
and the project uses [semantic versioning](https://semver.org/).

## [Unreleased]

### Added

- **TLS:** `--tls client|peer|all` serves the client API over HTTPS and makes the node-to-node
  API mutual TLS (only nodes with a certificate from the cluster's CA take part; a node checks
  that a peer's certificate names the address it dialled), with `--tls-cert`, `--tls-key` and
  `--tls-ca`. Failed handshakes are counted in `tidedb_tls_handshake_failures_total{api}`.
- **CLI:** `https://` node addresses with `--ca-cert`, and `tidedb certs ca|node` to create a
  CA and node certificates.
- **Helm chart:** `tls.enabled`, with a generated (kept across upgrades) or existing Secret;
  probes, `helm test` and the ServiceMonitor switch to HTTPS.

### Changed

- The image's health check uses `TIDEDB_NODE` (default `127.0.0.1:7070`), so it also works with
  TLS. The image build compiles the C parts of the ring cryptography library for the target.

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
