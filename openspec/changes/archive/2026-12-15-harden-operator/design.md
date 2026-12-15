# Design: harden the operator

## Context

The operator (`crates/tidedb-operator`) reconciles one TideDBCluster: each pass reads the
resource, the StatefulSet, its volume claims and the member list, picks one step with the pure
function `plan::decide`, takes it, and writes the status. The review of that change found four
gaps: writes that ignore concurrent changes, a guessed claim name, no probes, and no licence or
advisory check for dependencies. This change closes them without changing the decision rules.

## Decisions

### Optimistic concurrency, in plain words

Every Kubernetes object has a `metadata.resourceVersion`, a token that changes whenever the object
changes (its spec, its status, its labels). A write can include the version it was based on; the
API server then applies it only if the object still has that version, and otherwise refuses it
with `409 Conflict`. This is *optimistic* concurrency: nothing is locked, and a writer that lost a
race finds out and tries again with fresh data.

The operator's pass reads first and writes afterwards, so it uses the versions it read:

| Write | Precondition | What a conflict prevents |
|---|---|---|
| status of the TideDBCluster (`patch_status`, merge patch) | the resource's `resourceVersion` read at the start of the pass, or the one the pass's own previous status write returned | recording a decommission for a `spec.replicas` that was raised meanwhile; a second, stale operator overwriting the record of the first |
| replica count (`patch_scale` on the StatefulSet's scale subresource) | the StatefulSet's `resourceVersion` read in the pass | lowering the count over someone's `kubectl scale`, which could remove a pod that was never decommissioned |

Both patches carry `metadata.resourceVersion` next to the change. The API server checks it for
merge patches on the status subresource of a custom resource and on the scale subresource of a
StatefulSet (the scale's version is the StatefulSet's). Deleting a claim needs no precondition:
the operator deletes only claims of a pod that has already left and been removed.

A conflict is not an error of the operator. `KubeApi` turns a 409 into a `Conflict` error;
`Reconciler::reconcile` catches it, logs `a write was refused; looking again` at info level
with the reason (`the TideDBCluster tidedb changed since this pass read it`), and returns a
requeue after 500 ms (the error path would wait 5 s and log a warning). Because the decommission is recorded before the request is sent (unchanged),
a refused record means the request is never sent. Steps whose action is the status write itself
(`Finish` and `Cancel`, which clear the record) now record their event only after the write
succeeded, so a conflict cannot produce a duplicate `Decommissioned` or `ScaleInCancelled` event.
The pass writes the status at most twice (the record before a decommission, then the outcome);
the second write uses the version the first returned and is skipped when nothing changed.

The StatefulSet's version also changes when its status changes (a pod becomes ready), so a scale
can be refused because of a harmless status update. The next pass, half a second later, reads the
new version; StatefulSet status changes settle, so this cannot repeat for long.

### Claim names from the StatefulSet

Kubernetes names the claims of a StatefulSet pod `<template>-<statefulset>-<ordinal>`, one for
each entry of `spec.volumeClaimTemplates`. The operator reads the template names with the
StatefulSet (`StatefulSetView::claim_templates`), lists claims and keeps those whose name is
`<template>-<statefulset>-<ordinal>` for one of the templates, with an ordinal written the way
Kubernetes writes it (digits, no leading zero). After a pod is removed, the decision rules delete
its claims one per pass, in name order, and finish when none is left that is not already being
deleted. A StatefulSet without templates (no persistent volumes) has no claims to delete. A claim
whose name matches no template is never deleted, as before.

### Health endpoints

`tidedb-operator run` starts a small HTTP server (axum, already a dependency of the node) on
`--health-listen` (`TIDEDB_OPERATOR_HEALTH_LISTEN`, default `127.0.0.1:8080`, like the node's
loopback defaults; the chart sets `0.0.0.0:8080`). The reconciler reports to a shared `Health`
value when a pass starts and how it ended:

| Endpoint | 200 when | 503 when |
|---|---|---|
| `GET /health/live` | no pass is running, or the running one started less than 5 minutes ago | a pass has been running for more than 5 minutes: the operator is stuck, and a restart is safe |
| `GET /health/ready` | the latest finished pass succeeded (a conflict counts as success) | no pass has finished yet, or the latest one failed; the body has the error |

Liveness looks only at the operator itself, never at the nodes or the API server: restarting the
operator would not fix a slow API server or a down node, and the status already reports those.
A pass normally takes milliseconds; the Kubernetes client's own timeouts are under 5 minutes per
call. A pass that ends (even with an error) clears the "running" mark, also when its future is
dropped. Readiness tells `kubectl get deployment`, `kubectl rollout status` and `helm --wait`
whether the operator can do its job: an operator without the CRD, its resource or its rights
never becomes ready. The operator has no Service, so readiness routes no traffic.

The chart adds a container port `health` (8080) and:

```yaml
livenessProbe:  {httpGet: {path: /health/live,  port: health}, periodSeconds: 10, timeoutSeconds: 3, failureThreshold: 3}
readinessProbe: {httpGet: {path: /health/ready, port: health}, periodSeconds: 5,  timeoutSeconds: 3, failureThreshold: 3}
```

The NetworkPolicy selects only the nodes, so it does not affect the operator's port.

A test runs `tidedb-operator run --help` and compares its flags and environment variables with
the table in docs/deployment.md, as the node's test does for docs/operations.md.

### Dependency policy with cargo-deny

cargo-deny reads `Cargo.lock` and the crates' metadata and checks them against `deny.toml`:

- **Licences:** every crate's licence expression must be satisfiable from an allow-list of
  permissive licences, each used by at least one crate today (`unused-allowed-license = "deny"`
  keeps the list honest): Apache-2.0, Apache-2.0 WITH LLVM-exception, BSD-3-Clause, BSL-1.0, ISC,
  MIT, Unicode-3.0 and Zlib. A new licence needs a review and a line in `deny.toml`. Only the
  platforms TideDB builds and runs on (Linux and macOS, arm64 and x86-64) are checked, so crates
  used only on Windows, Android or wasm are left out.
- **Advisories:** the RustSec advisory database (fetched into the development container's cache
  volume, so `--net` is needed, as for the Trivy database). Vulnerabilities and unsound code
  always fail; unmaintained (`"all"`) and yanked crates fail too. An exception needs an `ignore`
  entry with the advisory ID and the reason.
- **Sources:** crates come from crates.io only; another registry or a Git dependency fails.

cargo-deny 0.22.3 (released 2026-12-03) is downloaded in `tools/dev/fetch.sh` for arm64 and
amd64 and checked against the SHA-256 of the release assets; the CI check job downloads the amd64
asset with the same check (`CARGO_DENY_VERSION`). `./check security` runs `cargo deny --locked
check licenses advisories sources` after the dependency-age rule; the CI check job runs the same
command. Trivy's scans stay: they also cover the image, the Dockerfile and the chart.

The first run failed on `serde_json` 1.0.156 (RUSTSEC-2026-0649: a `RawValue` deserialized from a
map could hold more than one JSON value; RUSTSEC-2026-0650: a crafted `RawValue` could bypass the
nesting limit). TideDB does not use `RawValue` itself, but `kube` and `k8s-openapi` parse API
server responses with `serde_json`. 1.0.157 (published 2026-12-07, 8 days ago) fixes both and
passes the 7-day rule.

### Testing

- Unit tests: the status and scale patches carry `metadata.resourceVersion`; claim names are
  matched per template (other templates, other StatefulSets, leading zeros and stray names are
  not); `view` collects the templates and the version; the decision rules delete every claim of
  the removed ordinal and then finish; `Health` reports live, stuck, ready and failed correctly.
- Cluster tests with real nodes and the in-memory Kubernetes, which now keeps a
  `resourceVersion` for the resource and the StatefulSet and refuses stale writes like the API
  server:
  - a resource changed between the read and the record: the record is refused, no request is
    sent, node 3 stays `up`, and the next pass follows the new `spec.replicas`;
  - a StatefulSet scaled by someone else between the read and the scale: the scale is refused
    and the other writer's count stays;
  - a StatefulSet with two claim templates and a stray claim: both claims of the removed pod are
    deleted, the stray one stays;
  - health over HTTP: not ready before the first pass, ready after it, not ready with the error
    after a failed pass and ready again after a good one; live turns 503 while a pass is stuck
    and 200 again when it ends.
- Each concurrency test is checked once against a broken operator that reads the version again
  just before writing (last writer wins), and the template test against the old hard-coded name.
- `scripts/k8s-e2e.sh --operator` also checks that the operator pod has both probes, is Ready and
  has not restarted at the end, and that the API server refuses a status patch and a scale patch
  (server-side dry run) that carry a stale `resourceVersion`. `scripts/vm-check k8s-secure` runs
  it.
- Dependency policy: `./check security` fails on the current `Cargo.lock` naming the two
  `serde_json` advisories and passes after the update; with a licence removed from the
  allow-list, `cargo deny check licenses` fails naming the crate that needs it.

## Risks

- **More 409s in the logs.** Each refused write costs one extra pass, logged at info level.
- **A new tool in the image and CI.** cargo-deny adds an 8 MB binary to the development image and
  a download of the advisory database to each `./check security`.
- **Advisories appear without a code change.** A new RustSec advisory can make `./check security`
  fail on a commit that passed yesterday; that is the point of the gate, and the fix is an update
  or a documented `ignore`.
