## MODIFIED Requirements

### Requirement: Scaling
Scaling out SHALL add nodes that stream their data before becoming ready. Scaling in SHALL
decommission the highest-numbered pods before reducing the replica count: automatically with the
operator (`operator.enabled`) when `replicaCount` is lowered, or otherwise with the provided
script. A decommissioned pod that restarts before it is removed SHALL stay alive but not ready.

#### Scenario: Scale out and back in
- **WHEN** a three-replica release is scaled to four and then back to three with the scale-down script
- **THEN** four members are `up` after scaling out; after scaling in, three are `up`, the removed node is `left`, and all data stays readable at `quorum`

#### Scenario: Scale out and back in with the operator
- **WHEN** a three-replica release with the operator is upgraded to `replicaCount=4` and then to `replicaCount=3` while a client writes at `quorum`
- **THEN** four members are `up` after scaling out; after scaling in, three are `up`, the removed node is `left`, its volume claim is deleted, the TideDBCluster is `Stable` with 3 replicas, no write failed and every acknowledged write is readable

## ADDED Requirements

### Requirement: Operator in the chart
With `operator.enabled=true` the chart SHALL deploy the operator as a one-replica Deployment with
the `Recreate` strategy and the nodes' pod security settings, with a ServiceAccount, a namespaced
Role limited to what the operator needs, a RoleBinding and a TideDBCluster whose `spec.replicas`
is `replicaCount`. The operator SHALL get only `ca.crt` and `admin-token` from the Secrets, and
the NetworkPolicy SHALL let it reach the client port.

#### Scenario: Chart renders the operator
- **WHEN** the chart is rendered with `operator.enabled=true`, TLS, authentication and the NetworkPolicy
- **THEN** the output has the Deployment, ServiceAccount, RoleBinding and TideDBCluster, a Role that only reads the release's TideDBCluster and StatefulSet, patches that TideDBCluster's status and that StatefulSet's scale subresource, lists and deletes volume claims and creates events, the operator mounts only `ca.crt` and `admin-token`, the NetworkPolicy admits the operator to the client port, and without `operator.enabled` none of them are rendered

### Requirement: Replica count left to the operator
With the operator, the chart SHALL ship the CRD in its `crds/` directory and, on upgrade, render
the StatefulSet's live replica count, so that Helm itself never removes pods.

#### Scenario: Helm upgrade keeps the live replica count
- **WHEN** a release with the operator and 4 running replicas is upgraded with `replicaCount=3`
- **THEN** the manifest Helm applied has `replicas: 4` for the StatefulSet and `replicas: 3` for the TideDBCluster
