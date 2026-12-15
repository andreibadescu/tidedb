# Tasks

## 1. Node

- [x] 1.1 Add `ring` as a direct dependency (the version already in `Cargo.lock`) and the `auth` module: token file parsing with line numbers, roles, hashing, the role each method and path needs; verify with unit tests
- [x] 1.2 Add `--auth-tokens`, load the file at startup, the middleware on the client API (401, 403, logs), the metrics, the startup warning and the reload task; verify with `tests/auth.rs` and process tests, and break the role check once to confirm a test fails
- [x] 1.3 Refuse a `--tls-key` that other users can read (root-owned keys may be group-readable) and write test keys with mode 0600; verify with unit tests of the rule and a process test

## 2. CLI

- [x] 2.1 Add `TIDEDB_TOKEN` and `--token-file` (also for the benchmark), the 401 hint, `tidedb token create` and `tidedb metrics`, and a test for the `--days` bounds; verify with CLI process tests

## 3. Chart and end-to-end test

- [ ] 3.1 Add `auth.*` to the chart (generated or existing Secret, env, volume, `helm test`, ServiceMonitor, NOTES) with render checks in `scripts/check-chart.sh`
- [ ] 3.2 Add `--auth` to `scripts/k8s-e2e.sh` (metrics through `tidedb metrics`), replace the `k8s-tls` mode of `scripts/vm-check` with `k8s-secure` and the CI matrix entry with `--tls --auth`; verify with `scripts/vm-check all`

## 4. Documentation

- [ ] 4.1 Update docs/operations.md (setting, how authentication works, token setup and rotation runbook, key permissions), docs/architecture.md, docs/deployment.md (chart values, metrics, kind test), docs/testing.md (scenario map), README, SECURITY.md, CONTRIBUTING.md and CHANGELOG.md

## Evidence
