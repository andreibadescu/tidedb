# Proposal: a Kubernetes operator that decommissions nodes on scale-in

## Why

Scaling a TideDB release in safely takes two manual steps: run `scripts/k8s-scale-down.sh`,
which decommissions the highest pods and deletes their volumes, then `helm upgrade` with the
lower `replicaCount`. Lowering `replicaCount` on its own makes Kubernetes delete the highest
pods at once. TideDB sees that as node failures: every key those nodes held is one copy short
until someone removes them by hand, and two removed nodes can take the last copies of some keys
with them. Tools that change the replica count without a person at a terminal (a GitOps
controller applying values from Git, an autoscaler, `kubectl scale`) cannot run the script at
all.

An *operator* is a program that runs inside the Kubernetes cluster, watches a resource that
describes what the user wants, and changes the cluster step by step until it matches. With one,
the safe procedure becomes what happens when the replica count changes.

## What changes

- **Operator:** a new `tidedb-operator` binary (crate `crates/tidedb-operator`, shipped in the
  same image). It manages one `TideDBCluster` resource (new custom resource definition
  `tidedbclusters.tidedb.andreibadescu.com`, version `v1alpha1`) whose `spec.replicas` is the
  wanted number of nodes and `spec.statefulSet` the StatefulSet that runs them, and it owns that
  StatefulSet's replica count:
  - scaling out raises the replica count; new nodes stream their data before they are ready,
    as today;
  - scaling in removes one node at a time, from the highest pod down: it decommissions the node
    through the node's admin API, waits until the cluster lists it as `left`, lowers the replica
    count by one and deletes the pod's volume claim;
  - it starts a decommission only while every pod is ready, every other node is `up`, no node is
    joining or leaving and no rollout is running, and otherwise waits and says why;
  - a failed decommission is reported as a Warning event and retried after 30 seconds; raising
    the replica count again cancels a scale-in whose node has not started leaving;
  - the resource's status shows the phase, a message, the node being removed, the replica
    counts and the label selector, and its scale subresource lets `kubectl scale` and
    autoscalers set `spec.replicas`;
  - it reaches the nodes through the client Service with the cluster's CA certificate and an
    admin token that it re-reads from its file for every request, so a rotated token works
    without a restart;
  - `tidedb-operator crd` prints the custom resource definition; the chart's copy is checked
    against it.
- **Node:** a decommission runs to the end even when the client that started it disconnects (an
  operator restart, a dropped `kubectl exec`), and a second request while it runs waits for the
  same result instead of failing with "node is leaving".
- **Helm chart:** `operator.enabled` deploys the operator (Deployment with one replica,
  ServiceAccount, and a Role limited to the release's TideDBCluster, the StatefulSet's scale
  subresource, volume claims and events), the TideDBCluster with `replicaCount`, and the CRD
  (in the chart's `crds/` directory). On upgrade the StatefulSet keeps its live replica count, so
  Helm itself never removes pods: `helm upgrade --set replicaCount=N` then scales safely in both
  directions. The NetworkPolicy lets the operator reach the client port.
- **Tests:** unit tests of the decision rules; cluster tests with real nodes and an in-memory
  Kubernetes API (scale in by one and by two, a restart of the operator during a decommission, a
  failed decommission, a `down` node); `scripts/k8s-e2e.sh --operator` scales out to 4 and back
  to 3 with `helm upgrade` while a client writes; `scripts/vm-check k8s-secure` and the secure CI
  job run `--tls --auth --operator`.
- **Review notes from the authentication change:**
  - the node reads the token file through one open file at startup too, as it already does on
    reload;
  - the node also refuses a token file that its group may change (a group member could give
    themselves an admin token);
  - only `GET` and `HEAD` reach the health probes without a token; other methods need one, like
    unknown paths;
  - the CLI warns when its `--token-file` can be read by other users, and an empty
    `TIDEDB_TOKEN` counts as unset, as now, which is documented and tested;
  - the docs say that refused-request and admin logs contain the request path, and so key names.
- **Review note from the TLS change:** `scripts/vm-check` takes the test-VM lock before it builds
  the image, so another project cannot take the lock during the build and waste it, and releases
  the lock if the build fails.
- Docs: the operator in docs/deployment.md (scaling, values, RBAC, the kind test),
  docs/architecture.md (what an operator does), docs/operations.md, docs/testing.md, README,
  SECURITY.md and CHANGELOG.md.

## Who benefits

Operators who scale TideDB on Kubernetes: lowering `replicaCount` (or applying it from Git, or
letting an autoscaler change it) no longer risks data, and the cluster's own status says what
the scale-in is doing or waiting for.

## Out of scope

- Creating the StatefulSet, Services or Secrets from the resource: the chart stays the way to
  deploy TideDB; the operator changes only the replica count and volume claims.
- Removing dead nodes automatically (`tidedb cluster remove`): whether a node is gone for good is
  a human decision; the status says what blocks the scale-in.
- Orchestrating upgrades, backups or repairs.
- Leader election, several operator replicas and a cluster-wide operator: each release runs one
  operator (Deployment with the `Recreate` strategy) with rights in its own namespace only.
- An admission webhook that blocks `kubectl scale statefulset`: with the operator running, the
  StatefulSet is scaled back to `spec.replicas` (pods removed directly come back with their
  volumes, like a restart).
