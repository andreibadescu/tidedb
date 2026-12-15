# Tasks

## 1. Dependencies and node TLS

- [x] 1.1 Add rustls, tokio-rustls (ring provider) and rcgen pinned with `=`, reqwest's `rustls-no-provider` feature; verify `scripts/dev --net ./check security` passes the dependency-age rule and the scans
- [x] 1.2 Add the `tls` module (provider, PEM loading, server and client configs), the `--tls*` settings with validation, TLS in the serve loop with a handshake timeout and the handshake failure counter, and HTTPS in the peer transport; verify with unit tests and the startup error scenarios
- [x] 1.3 Add `tests/tls.rs` cluster tests: HTTPS client API, plain HTTP refused, untrusted certificate, TLS cluster, foreign CA, peer client without a certificate, wrong peer name, metrics; break the peer verifier once to confirm a test fails

## 2. CLI

- [ ] 2.1 Add `--ca-cert` and `https://` support, and `tidedb certs ca|node`; verify with CLI process tests

## 3. Image and chart

- [ ] 3.1 Set the target C compiler in the Dockerfile's cross build and make the health check use `TIDEDB_NODE`; verify the image builds for arm64 and amd64, `scripts/check-image.sh` passes, and a TLS container becomes healthy
- [ ] 3.2 Make `scripts/vm delete` delete the VM's data disk and `scripts/vm-check` check the lock (`scripts/vm lock-free`) before building; verify with a lock held by another owner and an empty disk list after `scripts/vm delete`
- [ ] 3.3 Add `tls.*` to the chart (generated or existing Secret, env, probes, `helm test`, ServiceMonitor, annotations) and `--tls` to `scripts/k8s-e2e.sh` with a pod-proxy metrics scrape, and the `k8s-tls` mode of `scripts/vm-check`; verify `helm template` and `scripts/vm-check k8s-tls`

## 4. Documentation

- [ ] 4.1 Update docs/operations.md (settings, TLS setup, rotation runbook), docs/architecture.md (how TLS works here), docs/deployment.md (chart values, metric), docs/testing.md (scenario map), README, SECURITY.md and CHANGELOG.md

## Evidence
