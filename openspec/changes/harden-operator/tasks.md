# Tasks

## 1. Dependency policy

- [ ] 1.1 Pin cargo-deny 0.22.3 in `tools/dev/fetch.sh` (SHA-256 for arm64 and amd64), add `deny.toml` (licence allow-list, advisories, crates.io only) and run `cargo deny check licenses advisories sources` in `./check security` and the CI check job; verify that `./check security` fails on the `serde_json` advisories and that removing a licence from the allow-list fails the check
- [ ] 1.2 Update `serde_json` to 1.0.157 (7-day rule); verify with `scripts/dev --net ./check security`

## 2. Operator

- [ ] 2.1 Carry the read `resourceVersion` in the status and scale patches, turn 409 into a conflict that starts a new pass after 500 ms, and record the `Finish` and `Cancel` events only after their status write; verify with unit tests of the patches and cluster tests of a resource and a StatefulSet changed during a pass, each broken once (last writer wins) to confirm it fails
- [ ] 2.2 Read the StatefulSet's `volumeClaimTemplates` and delete every claim of a removed pod named after them; verify with unit tests of the name matching and the rules, and a cluster test with two templates and a stray claim, broken once (hard-coded `data-`) to confirm it fails
- [ ] 2.3 Add `--health-listen` with `GET /health/live` and `GET /health/ready`, and a test that keeps the flag table in docs/deployment.md in step with `tidedb-operator run --help`; verify with unit tests of `Health` and HTTP tests of a failed and a stuck pass

## 3. Chart and end-to-end test

- [ ] 3.1 Add the `health` port, `TIDEDB_OPERATOR_HEALTH_LISTEN` and the liveness and readiness probes to the operator Deployment; verify with render checks in `scripts/check-chart.sh`
- [ ] 3.2 Check the operator's probes, readiness and restarts, and the API server's refusal of stale `resourceVersion` patches, in `scripts/k8s-e2e.sh --operator`; verify with `scripts/vm-check k8s-secure`

## 4. Documentation

- [ ] 4.1 Update docs/deployment.md, docs/testing.md, SECURITY.md, CONTRIBUTING.md, AGENTS.md, README and CHANGELOG.md

## Evidence
