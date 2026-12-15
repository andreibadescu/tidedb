# Tasks

## 1. Review notes

- [ ] 1.1 Read the token file through one open file at startup and on reload, refuse a token file its group may change, and let only `GET` and `HEAD` reach the health probes without a token; verify with unit tests, `tests/auth.rs` and a process test, and break the group-write rule once to confirm a test fails
- [ ] 1.2 Warn in the CLI when `--token-file` can be read by other users and treat an empty or whitespace-only `TIDEDB_TOKEN` as unset; verify with CLI process tests
- [ ] 1.3 Add `scripts/vm lock` and take the lock in `scripts/vm-check` before the build, releasing it when the build fails; verify in a throw-away copy with recording stubs and a temporary lock

## 2. Node

- [ ] 2.1 Run a decommission as a task the node keeps until it finishes, and let a request that arrives meanwhile wait for its result; verify with cluster tests (a client that disconnects, a repeated request) and break it once to confirm the disconnect test fails

## 3. Operator

- [ ] 3.1 Add the `tidedb-operator` crate with `kube` and `k8s-openapi` pinned (7-day rule), the `TideDBCluster` types and `tidedb-operator crd`; verify with unit tests of the schema and `./check security`
- [ ] 3.2 Add the decision rules as a pure function and the reconciler over a Kubernetes and a nodes interface; verify with unit tests for every rule and gate
- [ ] 3.3 Add the node client (CA, token re-read per request) and the in-memory Kubernetes for tests; verify with cluster tests: scale in by one and by two, scale out, a down node, a failed and retried decommission, a cancelled scale-in, an operator restart while a node is leaving, and TLS with a rotated token
- [ ] 3.4 Wire `kube` (in-cluster client, controller on the one resource, status patches, events, scale subresource) into `tidedb-operator run`; verify on kind (task 4.3)

## 4. Image, chart and end-to-end test

- [ ] 4.1 Ship `tidedb-operator` in the image; verify with `scripts/check-image.sh`
- [ ] 4.2 Add `operator.*` to the chart (CRD in `crds/` checked against the code, Deployment, ServiceAccount, Role, RoleBinding, TideDBCluster, live replica count on upgrade, NetworkPolicy, NOTES); verify with render checks in `scripts/check-chart.sh`
- [ ] 4.3 Add `--operator` to `scripts/k8s-e2e.sh` (scale with `helm upgrade` while writing, check members, claims, status, events and the applied manifest), run it from `scripts/vm-check k8s-secure` and the secure CI job; verify with `scripts/vm-check all`

## 5. Documentation

- [ ] 5.1 Update docs/deployment.md (scaling with the operator, values, RBAC, the kind test), docs/architecture.md, docs/operations.md (token file rule, health methods, CLI token warning, what the logs contain), docs/testing.md, README, SECURITY.md, CONTRIBUTING.md and CHANGELOG.md

## Evidence
