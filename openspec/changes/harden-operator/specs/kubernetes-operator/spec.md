## MODIFIED Requirements

### Requirement: Safe scale-in
When `spec.replicas` is below the StatefulSet's replica count, the operator SHALL remove pods one
at a time from the highest ordinal: record the pod and its node ID in the status, decommission
the node, wait until the cluster lists it as `left`, lower the replica count by one and delete
that pod's volume claims, and no other claim. A scale-in whose node has started leaving SHALL be
finished even if `spec.replicas` is raised meanwhile.

#### Scenario: Scale in by one
- **WHEN** `spec.replicas` of a four-node cluster is lowered to 3
- **THEN** node 3 hands its data over and is `left` on every node, the StatefulSet has 3 replicas, the claim `data-<statefulset>-3` is deleted, every key written before is readable at `all` from the remaining nodes, the status is `Stable`, and `Decommissioning` and `Decommissioned` events were recorded

#### Scenario: Scale in by two
- **WHEN** `spec.replicas` of a five-node cluster is lowered to 3
- **THEN** node 4 and then node 3 are decommissioned, never both at once, both claims are deleted, and every key stays readable at `all`

## ADDED Requirements

### Requirement: Volume claims named by the StatefulSet
The volume claims of a pod SHALL be those named `<template>-<statefulset>-<ordinal>` for each of
the StatefulSet's `volumeClaimTemplates`; a claim whose name matches no template SHALL never be
deleted.

#### Scenario: Claims named by the StatefulSet's templates
- **WHEN** a four-node cluster whose StatefulSet has the claim templates `store` and `logs`, and a claim `data-<statefulset>-3` that matches neither, is scaled in to 3
- **THEN** `store-<statefulset>-3` and `logs-<statefulset>-3` are deleted with one `VolumeClaimDeleted` event each, and every other claim, including `data-<statefulset>-3`, stays

### Requirement: Writes based on a current read
Every status write and every change of the StatefulSet's replica count SHALL carry the
`resourceVersion` of the object as the operator read it in that pass, so that the API server
refuses the write if the object changed since. A refused write SHALL end the pass without the
step's other actions (no decommission request after a refused record), and the operator SHALL
look again within a second, without reporting an error.

#### Scenario: Resource changed during a pass
- **WHEN** `spec.replicas` of a stable four-node cluster is lowered to 3 and raised back to 4 between the operator's read and its record of the pod to remove
- **THEN** the record is refused, no decommission request is sent, no `Decommissioning` event is recorded, node 3 stays `up`, and the operator settles at `Stable` with 4 replicas

#### Scenario: StatefulSet changed during a pass
- **WHEN** someone scales the StatefulSet to 5 between the operator's read and its lowering of the replica count after node 3 left
- **THEN** the operator's scale is refused and the StatefulSet keeps 5 replicas; once it is scaled back to 4 the operator finishes the scale-in to 3

#### Scenario: Stale writes refused on Kubernetes
- **WHEN** the TideDBCluster's status and the StatefulSet's scale subresource are patched on a real API server with a `resourceVersion` that is no longer current
- **THEN** both patches are refused with a conflict, and the operator's own writes in the same cluster succeed

### Requirement: Operator health
`tidedb-operator run` SHALL serve `GET /health/live` and `GET /health/ready` on `--health-listen`.
Live SHALL answer 200 unless a reconcile pass has been running for longer than 5 minutes. Ready
SHALL answer 200 when the latest finished pass succeeded, and 503 with the error before the first
pass has finished or after a failed pass.

#### Scenario: Readiness follows the last pass
- **WHEN** the health endpoints are queried before the first pass, after a successful pass, after a pass that cannot read the TideDBCluster, and after the next successful pass
- **THEN** ready answers 503, 200, 503 with the error, and 200, while live answers 200 throughout

#### Scenario: Stuck pass fails liveness
- **WHEN** a pass hangs for longer than the stuck limit
- **THEN** live answers 503 naming how long the pass has been running, and 200 again once the pass ends

### Requirement: Operator flags documented
The operator's flag table in docs/deployment.md SHALL list exactly the flags and environment
variables of `tidedb-operator run`.

#### Scenario: Operator flags match the binary
- **WHEN** the test suite compares the table with `tidedb-operator run --help`
- **THEN** both list the same flags and the same environment variables
