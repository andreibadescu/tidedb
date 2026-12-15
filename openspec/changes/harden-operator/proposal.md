# Proposal: harden the operator

## Why

The independent review of the operator change passed it with risks worth fixing before anyone
relies on it:

- **Last writer wins.** The operator writes the TideDBCluster's status and the StatefulSet's
  replica count with merge patches that do not say which version of the object they were based
  on. If the object changes between the read and the write (a person raises `spec.replicas`
  while the operator is about to record a decommission, someone scales the StatefulSet, or a
  second operator is still running on a cut-off node during an upgrade), the operator overwrites
  the change and acts on a decision taken from stale data.
- **Claim names are guessed.** The operator assumes each pod has one volume claim named
  `data-<statefulset>-<ordinal>`. That is the chart's name today, but Kubernetes names claims
  after the StatefulSet's `volumeClaimTemplates`; a StatefulSet with another template name or
  more than one template would keep claims of removed pods, and a later scale-out would start a
  node on the old volume.
- **No probes.** The operator's Deployment has no liveness or readiness probe, so Kubernetes
  cannot tell a stuck operator from a working one, and `kubectl get deployment` shows it ready
  even when it cannot read its resource.
- **No licence or advisory gate for dependencies.** The 7-day age rule and the Trivy scan run
  in `./check security`, but nothing checks the licences of the 339 packages in `Cargo.lock`, and
  Trivy's database does not carry every RustSec advisory. Trying the gate found two advisories
  for the pinned `serde_json` 1.0.156 (RUSTSEC-2026-0649 and RUSTSEC-2026-0650) that Trivy did
  not report.

## What changes

- **Optimistic concurrency.** Every status write and every change of the StatefulSet's replica
  count carries the `resourceVersion` the pass read. If the object changed since, the API server
  refuses the write (HTTP 409 Conflict); the operator then drops the step, logs it and starts a
  new pass half a second later, so it only ever acts on a current read. A decommission is
  recorded in the status before it starts, as now, so a refused record means no request is sent.
- **Claim names from the StatefulSet.** The operator reads the StatefulSet's
  `volumeClaimTemplates` and treats `<template>-<statefulset>-<ordinal>` as the claims of a pod.
  After a scale-in it deletes every claim of the removed pod, one per template, and no other
  claim.
- **Health endpoints and probes.** `tidedb-operator run` serves `GET /health/live` and
  `GET /health/ready` on `--health-listen` (default `127.0.0.1:8080`). Live answers 200 unless a
  reconcile pass has been running for more than 5 minutes; ready answers 200 once the latest
  pass finished without an error, and 503 before the first pass or after a failed one, with the
  error. The chart listens on `0.0.0.0:8080` and adds a liveness and a readiness probe. A test
  keeps the operator's flag table in docs/deployment.md in step with `tidedb-operator run --help`.
- **Dependency policy.** A `deny.toml` and cargo-deny 0.22.3 (pinned by SHA-256 in the
  development container and in CI) check every crate for: a licence on a permissive allow-list,
  RustSec advisories (vulnerabilities, unsound, unmaintained and yanked crates fail), and crates
  from crates.io only. `./check security` and the CI check job run it. `serde_json` moves to
  1.0.157, which fixes both advisories.
- Docs: docs/deployment.md (conflicts, claim names, health and probes, flags), docs/testing.md,
  SECURITY.md (dependency policy), CONTRIBUTING.md, AGENTS.md, README and CHANGELOG.md.

## Who benefits

Operators of TideDB on Kubernetes: concurrent changes to the resource or the StatefulSet can no
longer be overwritten or acted on from stale data, StatefulSets with other claim names are
cleaned up correctly, and Kubernetes restarts a stuck operator and shows one that cannot work.
Contributors and users get a licence and advisory check on every dependency.

## Out of scope

- The other review notes, by design or self-healing: a `left` node stays Ready for a moment, so
  `GET /v1/cluster` through the Service can briefly answer 503; scaling the StatefulSet by hand
  past the recorded pod makes the operator wait until it is scaled back.
- Leader election and several operator replicas (one replica with `Recreate`, as before; the
  version checks make a second, stale operator harmless rather than impossible).
- Metrics for the operator, and an operator image of its own.
- Changing the chart's claim name or the scale-down script, which already match the chart.
