# Design: a Kubernetes operator that decommissions nodes on scale-in

## Context

The chart runs TideDB as a StatefulSet: pods `tidedb-0`, `tidedb-1`, ... with stable DNS names
and one volume each. Kubernetes scales a StatefulSet in by deleting the highest pods, which
TideDB treats as failures. The right procedure is in `scripts/k8s-scale-down.sh`: decommission
each pod above the target from the highest down (`POST /v1/admin/decommission`, which hands the
node's data to the nodes that take over its key ranges and marks it `left`), wait until the
cluster sees it as `left`, then scale the StatefulSet and delete the removed pods' volumes so a
later scale-out starts fresh nodes. This change moves that procedure into a controller that runs
in the cluster.

## Decisions

### What the operator does, in plain words

Kubernetes works by *reconciliation*: a controller compares what a resource asks for (its
`spec`) with what exists, takes one step towards it, and looks again. The TideDB operator is
such a controller for one resource, a `TideDBCluster`:

```yaml
apiVersion: tidedb.andreibadescu.com/v1alpha1
kind: TideDBCluster
metadata:
  name: tidedb
spec:
  replicas: 3          # the wanted number of nodes
  statefulSet: tidedb  # the StatefulSet that runs them, in the same namespace
status:
  phase: ScalingIn     # Stable, ScalingOut, ScalingIn or Waiting
  message: "decommissioning tidedb-3 (node 4f2a9c1e): handing its data over"
  replicas: 4          # the StatefulSet's replica count
  readyReplicas: 3
  decommissioning: {pod: tidedb-3, ordinal: 3, nodeId: 4f2a9c1e-...}
  selector: app.kubernetes.io/instance=tidedb,app.kubernetes.io/name=tidedb
  observedGeneration: 7
```

Each pass reads the resource, the StatefulSet, the volume claims and the cluster's member list,
decides one step, does it, and writes the status. Because every pass starts from what it reads,
the operator can be stopped and restarted at any point. The one thing it cannot read back from
the cluster, which node it chose to decommission, it writes to the resource's status before it
starts, so that survives a restart too.

Only the replica count and the volume claims are the operator's. The chart keeps defining the
pods, Services and Secrets; a full operator that creates everything from the resource would
duplicate the chart and is out of scope.

### The decision rules

A pure function takes what was read and returns one step; the rules are checked in this order:

| # | Situation | Step |
|---|---|---|
| 1 | `status.decommissioning` names pod P, P is the highest pod of the StatefulSet, its node is `left` | lower the replica count to P's ordinal |
| 2 | the same, the node is `leaving` | wait; make sure a decommission request is open (it joins the running one), but after a failed request only once the retry delay has passed (the member list can lag behind) |
| 3 | the same, the node is `up`, no request is open, and `spec.replicas` is at least the replica count | cancel the scale-in: clear `decommissioning` |
| 4 | the same, the node is `up` | send the decommission request, unless one is open or the last one failed less than 30 s ago |
| 5 | the same, the node is `down`, `joining` or missing, or P is not the highest pod | wait, saying so (a person decides what to do) |
| 6 | P is no longer in the StatefulSet and its volume claim exists | delete the claim |
| 7 | P is no longer in the StatefulSet and its claim is gone | clear `decommissioning`; event `Decommissioned` |
| 8 | a claim of a pod above the replica count is still being deleted | wait (a pod created now would wait for that claim) |
| 9 | `spec.replicas` is above the replica count | raise the replica count to `spec.replicas` |
| 10 | `spec.replicas` is below it and the gates hold | record the highest pod and its node ID in `decommissioning`; event `Decommissioning` |
| 11 | `spec.replicas` is below it and a gate fails | wait, naming the gate |
| 12 | otherwise | stable (`ScalingOut` until every pod is ready) |

The gates for starting a decommission (rule 10): the StatefulSet has seen its latest spec, has no
rollout in progress and has every pod ready; in the member list every member that is not `left`
is `up`, there are exactly as many of them as pods, and each pod matches exactly one of them. The
last two also protect against a member list from a node that has just restarted and does not
know everyone yet.

A scale-in that has started is finished even if `spec.replicas` goes up again meanwhile (rule 1
before rule 9): the node has already handed its data over, so it leaves, and the scale-out then
creates a fresh pod in its place. Only a decommission that has not started leaving can be
cancelled (rule 3). `spec.replicas` below the replication factor is allowed, as with the script,
with a Warning event; below 1 the resource's schema refuses it.

### Matching pods to nodes

Each pod advertises its client address as `<pod>.<peer service>.<namespace>.svc.<domain>:7070`,
so a member belongs to pod P when its address starts with `P.`. After a scale-in and a new
scale-out, the member list can hold two members for one address: the old `left` one (members
that left are remembered for the tombstone grace period) and the new one. That is why the
operator records the node ID it decommissions and later looks at that ID, and why the gates
count only members that are not `left`: a fresh pod whose node has not joined yet never looks
like the old `left` node.

The member list comes from `GET /v1/cluster` through the client Service, which answers from any
ready node. The decommission request goes to the pod's own advertised address, which its TLS
certificate names.

### The decommission request

A decommission takes as long as the node needs to hand its data over: seconds to minutes. The
operator sends the request from a background task with a 10-minute timeout and keeps reconciling
meanwhile; the open request and the last failure are kept in memory. The outcome shows up in
the member list (`left`, or `up` again after a failure, with the error in the response).

On the node, the handler used to run the decommission itself. If the client disconnects, the
HTTP server drops the handler, which would stop the decommission halfway and leave the node
`leaving` for good. The node now runs it as a separate task that it keeps until it finishes; the
request only waits for the result. A request that arrives while one is running waits for the
same result, so an operator that restarted simply asks again.

### Volumes

After the replica count is lowered, the operator deletes the removed pod's claim
(`data-<statefulset>-<ordinal>`), so a later scale-out starts that pod as a new node instead of
one that remembers it was decommissioned. Kubernetes keeps a claim that a pod still uses until
the pod is gone. The operator deletes only the claim of the pod it decommissioned (a positive
`left`), never claims it cannot account for: a claim of a node that was removed without a
decommission may hold the only copy of some data.

### Helm and the replica count

With `operator.enabled`, Helm must not change the StatefulSet's replica count, or `helm upgrade
--set replicaCount=3` would delete a pod before the operator could decommission it. The chart
therefore renders `replicas` as the live value when the StatefulSet exists (Helm's `lookup`) and
as `replicaCount` on install, and passes `replicaCount` to the TideDBCluster. Leaving `replicas`
out of the template instead would not work: when an existing release switches to the operator,
Helm would remove the field and Kubernetes would default it to 1, deleting all pods but one. With
the same value as the live object, Helm's apply changes nothing and conflicts with nobody.
`helm template` (no cluster) renders `replicaCount`.

`kubectl scale tidedbcluster tidedb --replicas=N` also works, but the next `helm upgrade` sets
`replicaCount` again; with Helm, change `replicaCount`.

### The custom resource definition

The CRD is generated from the Rust types (`tidedb-operator crd`) and stored in the chart's
`crds/` directory; a test fails when the two differ. Helm installs files in `crds/` with the
release if the CRD does not exist yet, and never upgrades or deletes them, so uninstalling a
release cannot delete other releases' resources. Installing it needs the right to create CRDs
(cluster-wide); `helm install --skip-crds` installs without it when the operator is not used.
The schema requires `replicas` of at least 1 and a non-empty `statefulSet`. Printer columns show
the wanted and current replicas, ready pods and phase in `kubectl get tidedbclusters`.

### Least privilege

Each release runs its own operator, with a namespaced Role:

| Resource | Verbs | Why |
|---|---|---|
| `tidedbclusters` (only the release's, by name) | get, list, watch | read the wanted state |
| `tidedbclusters/status` (by name) | get, patch | report |
| `statefulsets` (by name) | get, list, watch | read replicas, readiness, selector |
| `statefulsets/scale` (by name) | get, patch | change only the replica count, never the pod template |
| `persistentvolumeclaims` | list, delete | delete the removed pod's claim (claim names cannot be listed in a Role) |
| `events` (`events.k8s.io`) | create, patch | report steps on the resource |

It needs no access to Secrets: the chart mounts only `ca.crt` from the TLS Secret and only
`admin-token` from the token Secret into the operator's pod. The pod runs with the same security
settings as the nodes (non-root, read-only root filesystem, no capabilities, `RuntimeDefault`
seccomp). One replica with the `Recreate` strategy means two operators never act at once
during an upgrade of the operator; Kubernetes restarts it if it crashes, and the decision rules
make a restart harmless, so leader election is not needed.

The admin token is re-read from its file for every request: the kubelet refreshes the mounted
Secret when the token is rotated.

### Libraries and packaging

The operator uses `kube` 5.3.0 (client, runtime, derive; rustls with the ring provider, like the
node) and `k8s-openapi` 0.29.0 with the Kubernetes 1.33 API types, the oldest that crate
supports, which work against newer API servers (kind runs 1.37). `kube` is the standard Rust
Kubernetes client: it handles in-cluster configuration, the rotating service account token,
watches that reconnect, and the controller loop with error backoff. Writing that by hand would
be less code to compile but more code to get right. The cost is 78 more crates in `Cargo.lock`
(one, `ahash`, pinned back a version for the 7-day rule) and a longer clean build; every new crate goes through the 7-day age rule and the
Trivy scan.

The binary ships in the existing image (`/usr/local/bin/tidedb-operator`): one image to build,
scan and pin, and the operator's version always matches the nodes'. It adds a few megabytes.

The controller watches the one TideDBCluster by name and also requeues itself: every 2 seconds
while a step is in progress and every 30 seconds when stable, which also notices StatefulSet
changes without watching it.

### Testing

- Unit tests of the decision function cover each rule and gate.
- Cluster tests (`crates/tidedb-operator/tests/operator.rs`) run real in-process nodes with an
  in-memory implementation of the Kubernetes calls: lowering the fake StatefulSet stops the
  highest nodes, raising it starts new ones. They cover scale-in by one and by two, a restart of
  the operator while a node is leaving, a decommission that fails and is retried, and a `down`
  node that blocks the scale-in.
- Node tests cover a decommission whose client disconnects and a repeated request.
- `scripts/k8s-e2e.sh --operator` installs with `operator.enabled=true`, scales to 4 and back to
  3 with `helm upgrade` while a client writes at `quorum`, and checks the member list, the
  volume claims, the resource's status and events, and that every acknowledged write is
  readable. `scripts/vm-check k8s-secure` and the secure CI job add `--operator`, so the operator
  is tested with TLS and tokens; the plain run keeps testing `scripts/k8s-scale-down.sh`.

### Review notes folded in

- **Token file read once.** `TokenFile::load` opens the file once, checks the mode on that open
  file and reads it, sharing the function the reload uses.
- **Group-writable token files.** The node refuses a token file that its group or other users
  may change (mode bits `0o022`), at startup and on reload: whoever can change it can give
  themselves an admin token. Kubernetes mounts Secrets read-only (the chart uses 0440).
- **Health probes.** Only `GET` and `HEAD` on `/health/live` and `/health/ready` skip the token
  check, as the spec says; other methods are treated like unknown paths (any valid token, then
  `405`).
- **CLI token file.** The CLI prints a warning (and continues) when `--token-file` can be read by
  other users, using the rule the node applies to TLS keys: no access for other users, and none
  for the group unless the file is owned by root (Kubernetes Secret mounts). An empty or
  whitespace-only `TIDEDB_TOKEN` counts as unset, so `TIDEDB_TOKEN=` in an environment file means
  "no token" and does not clash with `--token-file`.
- **Logs.** Refused requests (403 at info, 401 at debug) and admin requests are logged with the
  request path, which for key requests contains the key. docs/operations.md and SECURITY.md say
  so: keep secrets out of key names, or protect the logs like the data.
- **Test-VM lock before the build.** `scripts/vm lock` takes the lock (or confirms TideDB holds
  it) without creating the VM; `scripts/vm-check` calls it before building the image and
  releases the lock if the build fails.

## Risks

- **A decommission that cannot finish** (a node the data should go to is unreachable) blocks the
  scale-in; the operator retries every 30 seconds with a Warning event. Restoring `replicaCount`
  cancels it while the node is still `up`.
- **A pod removed outside the operator** (`kubectl scale statefulset`, a manual decommission)
  can leave a claim the operator will not delete; the docs say how to clean up.
- **Helm and `kubectl scale` both write `spec.replicas`.** Helm wins at the next upgrade.
- **The CRD is cluster-wide and Helm never upgrades it.** A later change to the schema needs
  `kubectl apply -f deploy/helm/tidedb/crds/`; the docs say so.
