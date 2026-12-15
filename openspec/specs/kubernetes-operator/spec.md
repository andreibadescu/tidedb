# kubernetes-operator Specification

## Purpose

Scales a TideDB cluster on Kubernetes from one resource, decommissioning each node before its
pod and volume claim are removed, so lowering the replica count never loses a copy of the data.

## Requirements

### Requirement: TideDBCluster resource
`tidedb-operator` SHALL manage one namespaced `TideDBCluster` resource (group
`tidedb.andreibadescu.com`, version `v1alpha1`) whose `spec.replicas` (at least 1) is the wanted
number of nodes and `spec.statefulSet` names their StatefulSet. Its status SHALL show the phase
(`Stable`, `ScalingOut`, `ScalingIn` or `Waiting`), a message, the pod being removed, the
replica and ready counts and the label selector; its scale subresource SHALL map to
`spec.replicas`.

#### Scenario: Replicas below one refused
- **WHEN** a TideDBCluster on a Kubernetes API server is changed to `replicas: 0`
- **THEN** the API server refuses the change

### Requirement: CRD generated from the code
`tidedb-operator crd` SHALL print the custom resource definition generated from the operator's
types, and the chart's copy SHALL be identical to it.

#### Scenario: CRD in the chart matches the code
- **WHEN** the test suite compares `deploy/helm/tidedb/crds/tidedbclusters.yaml` with the definition generated from the code
- **THEN** they are identical, and the definition has the scale and status subresources and a schema that requires `replicas` of at least 1 and a non-empty `statefulSet`

### Requirement: Safe scale-in
When `spec.replicas` is below the StatefulSet's replica count, the operator SHALL remove pods one
at a time from the highest ordinal: record the pod and its node ID in the status, decommission
the node, wait until the cluster lists it as `left`, lower the replica count by one and delete
that pod's volume claim, and no other claim. A scale-in whose node has started leaving SHALL be
finished even if `spec.replicas` is raised meanwhile.

#### Scenario: Scale in by one
- **WHEN** `spec.replicas` of a four-node cluster is lowered to 3
- **THEN** node 3 hands its data over and is `left` on every node, the StatefulSet has 3 replicas, the claim `data-<statefulset>-3` is deleted, every key written before is readable at `all` from the remaining nodes, the status is `Stable`, and `Decommissioning` and `Decommissioned` events were recorded

#### Scenario: Scale in by two
- **WHEN** `spec.replicas` of a five-node cluster is lowered to 3
- **THEN** node 4 and then node 3 are decommissioned, never both at once, both claims are deleted, and every key stays readable at `all`

### Requirement: Scale-out
When `spec.replicas` is above the StatefulSet's replica count, the operator SHALL raise the replica
count to `spec.replicas`; the status SHALL be `ScalingOut` until every pod is ready.

#### Scenario: Scale out through the resource
- **WHEN** `spec.replicas` of a three-node cluster is raised to 4
- **THEN** the StatefulSet gets 4 replicas, the status is `ScalingOut` until the fourth pod is ready and then `Stable`

### Requirement: Gates before a decommission
The operator SHALL start a decommission only while the StatefulSet has observed its latest spec,
has no rollout in progress and has every pod ready, and while every member of the cluster that
is not `left` is `up`, matches exactly one pod, and there are as many such members as pods.
Otherwise it SHALL wait with the status `Waiting` and a message naming the cause. Raising
`spec.replicas` back SHALL cancel a scale-in whose node is still `up` and has no request open.

#### Scenario: Down node blocks scale-in
- **WHEN** `spec.replicas` of a four-node cluster is lowered to 3 while node 1 is down
- **THEN** no decommission request is sent and the status is `Waiting` with a message naming the down node; once node 1 is back, the scale-in completes

#### Scenario: Scale-in cancelled
- **WHEN** a decommission has failed and the node is `up` again, and `spec.replicas` is raised back to the StatefulSet's replica count
- **THEN** the operator clears the pod from the status, removes no pod, and the status becomes `Stable`

### Requirement: Failures and restarts
A decommission that fails SHALL be reported with a Warning event and in the status message, with
the node's error, and SHALL be retried after 30 seconds. An operator that restarts while a node is
leaving SHALL finish that scale-in.

#### Scenario: Failed decommission retried
- **WHEN** the node being decommissioned cannot hand its data over because the node taking it over is cut off
- **THEN** a `DecommissionFailed` Warning event and the status message carry the node's error, the node is `up` again, and after the cut is healed the retried decommission completes

#### Scenario: Operator restarted during a decommission
- **WHEN** the operator is stopped while a node is `leaving` and a new operator is started
- **THEN** the new operator finishes the scale-in: the node is `left`, the replica count is lowered and the claim deleted

### Requirement: Reaching the nodes
The operator SHALL read the member list through the client Service URL (`--node`) and send the
decommission request to the pod's advertised client address, with the CA certificate from
`--ca-cert` for HTTPS and the token from `--token-file`, which it SHALL read again for every
request.

#### Scenario: Operator with TLS and a rotated token
- **WHEN** the nodes require TLS and a token, and the operator's token file is replaced by a new admin token between two scale-ins
- **THEN** both scale-ins complete, the second with the new token
