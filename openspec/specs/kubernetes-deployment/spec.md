# kubernetes-deployment Specification

## Purpose

Packages TideDB for Kubernetes as a Helm chart that forms a cluster automatically, survives pod failures and voluntary disruptions, upgrades with rolling restarts, scales in both directions safely and follows security best practices.

## Requirements

### Requirement: Cluster forms on install
Installing the chart SHALL create a StatefulSet with a stable network identity and a persistent volume per pod. A headless peer Service SHALL publish addresses of pods that are not ready yet, so that seeds resolve during startup, and a ClusterIP Service SHALL serve clients. Each pod SHALL advertise its stable DNS name, and pod 0 SHALL be the seed. `helm install --wait` SHALL return once every pod is ready and the cluster has formed.

#### Scenario: Install three replicas
- **WHEN** the chart is installed with `replicaCount=3` on a kind cluster
- **THEN** three pods become ready, every node lists three members as `up`, and `helm test` passes

### Requirement: Probes and graceful termination
Pods SHALL use `/health/live` for startup and liveness probes and `/health/ready` for readiness. A pre-stop delay SHALL let the endpoint removal propagate before the node shuts down. The termination grace period SHALL cover the delay and the drain timeout.

#### Scenario: Deleted pod recovers
- **WHEN** one pod is deleted while clients write at `quorum`
- **THEN** writes keep succeeding, the pod is recreated with the same identity and volume, becomes ready, and holds the writes it missed

### Requirement: Rolling restarts without data loss
A rolling restart (`kubectl rollout restart`) SHALL replace one pod at a time, waiting for each to be ready. A PodDisruptionBudget SHALL allow at most one pod to be unavailable at a time.

#### Scenario: Restart under load
- **WHEN** a rolling restart runs while a client writes and reads at `quorum`
- **THEN** the rollout completes, every acknowledged write is readable afterwards, and the error rate during the rollout is reported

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

### Requirement: Secure by default
Pods SHALL run as a non-root user with a read-only root filesystem, no privilege escalation, all capabilities dropped and the `RuntimeDefault` seccomp profile. An optional NetworkPolicy SHALL allow the peer port only from TideDB pods.

#### Scenario: Rendered security settings
- **WHEN** the chart is rendered with default values
- **THEN** the pod spec sets `runAsNonRoot`, `readOnlyRootFilesystem`, `allowPrivilegeEscalation: false`, `capabilities.drop: [ALL]` and `seccompProfile: RuntimeDefault`

### Requirement: Monitoring integration
Pods SHALL carry Prometheus scrape annotations. The chart SHALL optionally create a ServiceMonitor and a PrometheusRule with the TideDB alert rules, for clusters running the Prometheus Operator.

#### Scenario: Optional operator resources
- **WHEN** the chart is rendered with `serviceMonitor.enabled=true` and `prometheusRule.enabled=true`
- **THEN** the output contains a ServiceMonitor for the client port and a PrometheusRule containing the TideDB alerts

### Requirement: TLS in the chart
With `tls.enabled=true` the chart SHALL run every node with `--tls all`, using the Secret named
by `tls.existingSecret` or a CA and certificate it generates once and keeps across upgrades. The
probes, the `helm test` pod, the CLI inside the pods and the ServiceMonitor SHALL use HTTPS.

#### Scenario: Chart renders TLS
- **WHEN** the chart is rendered with `tls.enabled=true` and the ServiceMonitor enabled
- **THEN** the output has a Secret with `tls.crt`, `tls.key` and `ca.crt`, `TIDEDB_TLS=all`, HTTPS probes, and an HTTPS ServiceMonitor with the CA

#### Scenario: Existing Secret used
- **WHEN** the chart is rendered with `tls.enabled=true` and `tls.existingSecret=my-tls`
- **THEN** no Secret is generated and the pods mount `my-tls`

#### Scenario: TLS cluster on kind
- **WHEN** `scripts/k8s-e2e.sh --tls` runs in the test VM
- **THEN** every step passes over HTTPS, including the pod deletion under writes, the rolling restart, scaling in with decommission and the metrics scrape, and the generated Secret is unchanged by the upgrades

### Requirement: Authentication in the chart
With `auth.enabled=true` the chart SHALL run every node with a token file from the Secret named
by `auth.existingSecret` or from a Secret it generates once, with an `admin` and a `monitor`
token, and keeps across upgrades. The Secret SHALL be mounted as a directory so that token
changes reach the nodes without a restart. The CLI inside the pods, `scripts/k8s-scale-down.sh`
and the `helm test` pod SHALL use the admin token, and the ServiceMonitor the monitor token.

#### Scenario: Chart renders authentication
- **WHEN** the chart is rendered with `auth.enabled=true` and the ServiceMonitor enabled
- **THEN** the output has a Secret with `tokens`, `admin-token` and `monitor-token` whose token file lists the hashes of both tokens, `TIDEDB_AUTH_TOKENS` and `TIDEDB_TOKEN_FILE` in the pods, the Secret mounted without `subPath`, the helm test pod with the admin token, and a ServiceMonitor with a bearer token from `monitor-token`

#### Scenario: Existing token Secret used
- **WHEN** the chart is rendered with `auth.enabled=true` and `auth.existingSecret=my-tokens`
- **THEN** no token Secret is generated, and the pods, the helm test pod and the ServiceMonitor use `my-tokens`

#### Scenario: Secure cluster on kind
- **WHEN** `scripts/k8s-e2e.sh --tls --auth` runs in the test VM
- **THEN** every step passes with tokens over HTTPS, a request without a token gets `401`, the monitor token cannot write, a token added to the Secret is accepted by every pod without a restart, and the generated Secrets are unchanged by the upgrades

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

### Requirement: Operator health checks in the chart
With `operator.enabled=true` the operator container SHALL listen for health checks on all
addresses on a `health` port, with a liveness probe on `/health/live` and a readiness probe on
`/health/ready`.

#### Scenario: Chart renders the operator probes
- **WHEN** the chart is rendered with `operator.enabled=true`, TLS and authentication
- **THEN** the operator container has the port `health` (8080), `TIDEDB_OPERATOR_HEALTH_LISTEN=0.0.0.0:8080`, a liveness probe on `/health/live` and a readiness probe on `/health/ready`, both on that port

#### Scenario: Operator ready on kind
- **WHEN** the secure kind test installs the chart with the operator and scales out and back in
- **THEN** the operator pod has both probes, is Ready, and has not restarted by the end of the test

### Requirement: Zones from node labels
With `topology.fromNodeLabels=true` the chart SHALL set each node's zone and region from the
pod labels `topology.kubernetes.io/zone` and `topology.kubernetes.io/region` (which Kubernetes
1.35 and later copies from the node) through the downward API, without extra permissions, and
SHALL spread pods across zones. It SHALL be off by default, so existing releases keep the empty
zones their data directories pin.

#### Scenario: Rendered topology settings
- **WHEN** the chart is rendered with `topology.fromNodeLabels=true`, and with default values
- **THEN** the first sets `TIDEDB_ZONE` and `TIDEDB_REGION` from those pod labels and spreads pods across zones, and the second sets neither

#### Scenario: Pods take their node's zone
- **WHEN** the chart is installed with `topology.fromNodeLabels=true` on a kind cluster whose node is labelled with zone `kind-a` and region `kind`
- **THEN** every member in `GET /v1/cluster` has zone `kind-a` and region `kind`
