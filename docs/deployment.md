# Deploying and running TideDB

How TideDB is packaged, deployed, monitored and shipped:

| What | Where | Verified by |
|---|---|---|
| Container image | `Dockerfile` | build, run checks and Trivy scan below |
| Local stack: 3 nodes, Prometheus, Grafana | `deploy/compose/` | `docker compose up` checks below |
| Grafana dashboard | `deploy/grafana/` | `scripts/check-monitoring.sh` |
| Alert rules | `deploy/prometheus/alerts.yml` | `promtool check rules`, failure demo |
| Helm chart | `deploy/helm/tidedb/` | `helm lint --strict`, `scripts/k8s-e2e.sh` on kind |
| Safe scale-in | the operator (`crates/tidedb-operator`, `operator.enabled`), or `scripts/k8s-scale-down.sh` | `scripts/k8s-e2e.sh --operator`, `scripts/k8s-e2e.sh` |
| CI/CD | `.github/workflows/ci.yml` | `actionlint`; every step runs a command verified locally |

For node configuration, see [operations.md](operations.md). For how the database works, see
[architecture.md](architecture.md).

## Container image

```bash
docker buildx build --load -t tidedb:local .
docker run -d --name tidedb -p 127.0.0.1:7070:7070 \
  -e TIDEDB_ADVERTISE=tidedb:7071 -v tidedb-data:/var/lib/tidedb tidedb:local
tidedb health && tidedb put hello world
```

**Build:**

- Two stages. The build stage (`rust:1.100.0-slim-trixie`) compiles the release binaries with
  the pinned toolchain and `--locked` dependencies. BuildKit cache mounts keep the cargo
  registry and compiled dependencies between builds.
- The runtime stage (`debian:trixie-…-slim`) holds only `tidedb-server` and `tidedb`, plus
  Debian's security updates.
- Both base images are pinned by digest.
- On machines with little memory, pass `--build-arg CARGO_BUILD_JOBS=1`.
- Multi-arch: `docker buildx build --platform linux/amd64,linux/arm64 -t tidedb .`

**Runtime:**

- Runs as UID/GID 10001 and works with `--read-only`. Data lives in the volume
  `/var/lib/tidedb`.
- Defaults: listen on `0.0.0.0:7070` (clients) and `0.0.0.0:7071` (peers), JSON logs.
- `TIDEDB_ADVERTISE` must be set. The node refuses to start without it rather than
  advertise an address peers cannot reach.
- Every other setting is a `TIDEDB_*` variable (see the configuration reference).
- The health check runs `tidedb health` against `TIDEDB_NODE` (default `127.0.0.1:7070`).
  `docker stop` drains, flushes and exits with code 0.
- TLS: mount the certificate files and set `TIDEDB_TLS`, `TIDEDB_TLS_CERT`, `TIDEDB_TLS_KEY`
  (and `TIDEDB_TLS_CA` for `peer`/`all`). With TLS on the client API, also set
  `TIDEDB_NODE=https://localhost:7070` and `TIDEDB_CA_CERT`, so the health check and
  `docker exec ... tidedb` use HTTPS. The image has no system CA certificates, so the CLI
  inside it needs `TIDEDB_CA_CERT` for HTTPS. `tidedb certs` runs in the image too:

  ```bash
  docker run --rm -v tidedb-tls:/var/lib/tidedb --entrypoint tidedb tidedb:local certs ca --out /var/lib/tidedb
  docker run --rm -v tidedb-tls:/var/lib/tidedb --entrypoint tidedb tidedb:local \
    certs node --ca /var/lib/tidedb --out /var/lib/tidedb --name node --host tidedb
  docker run -d --name tidedb -e TIDEDB_ADVERTISE=tidedb:7071 -e TIDEDB_TLS=client \
    -e TIDEDB_TLS_CERT=/etc/tidedb/tls/node.crt -e TIDEDB_TLS_KEY=/etc/tidedb/tls/node.key \
    -e TIDEDB_NODE=https://localhost:7070 -e TIDEDB_CA_CERT=/etc/tidedb/tls/ca.crt \
    -v tidedb-tls:/etc/tidedb/tls:ro -v tidedb-data:/var/lib/tidedb tidedb:local
  ```

**Architectures:** `linux/amd64` and `linux/arm64`, so the image also runs on Apple Silicon
and Graviton. The build stage runs on the build machine's own architecture and cross-compiles
Rust for the target with a cross compiler (it links the binaries and compiles the C and
assembly parts of ring, the cryptography library behind TLS). Only the runtime stage's package commands run under
emulation, so a multi-arch build takes about the same time as a single one. The first
published release was amd64-only and could not be pulled on an arm64 Mac, which is how this
was found.

**Size:** 132 MB unpacked (Debian slim is most of it), with Debian's CA certificates since
backups: the CLI in the image verifies HTTPS object storage against them (see
[Backups and restore](operations.md#backups-and-restore); a Kubernetes CronJob is shown there).

**Checks run on 2026-12-14:**

| Check | Result |
|---|---|
| Start without `TIDEDB_ADVERTISE` | exit 1: `--peer-listen 0.0.0.0:7071 is a wildcard address; set --advertise ...` |
| `--read-only --cap-drop ALL --security-opt no-new-privileges`, volume mounted | `healthy`; `id` gives `uid=10001(tidedb)` |
| Write, `docker stop`, new container on the same volume | exit code 0; log ends with `shutdown complete`; the value is readable from the new container |
| Trivy 0.77.0, `--severity CRITICAL,HIGH --ignore-unfixed` | first run: 7 HIGH in Debian packages (glibc, OpenSSL, zstd) → added `apt-get upgrade` → **0** |

## Local stack with docker compose

```bash
cd deploy/compose
docker compose up -d --build --wait     # 3 nodes + Prometheus + Grafana
tidedb cluster status                    # node 1 on 127.0.0.1:7070; nodes 2 and 3 on 7080, 7090
open http://127.0.0.1:3000               # Grafana: TideDB dashboard, anonymous viewer
open http://127.0.0.1:9090/alerts        # Prometheus: targets and alert rules
docker compose down -v                   # stop and delete all data
```

Ports are bound to `127.0.0.1` only. The nodes run with a read-only root filesystem, all
capabilities dropped and `no-new-privileges`.

**Failure demo** (recorded on 2026-12-14):

```bash
tidedb bench --ops 400000 --concurrency 8 --write-ratio 0.3 --nodes 127.0.0.1:7070,127.0.0.1:7090 &
docker compose stop tidedb-2
tidedb put during-outage "still works" -c quorum     # ok (2 replicas acknowledged)
# after ~1 min, Prometheus: TideDBNodeDown firing for tidedb-2:7070; hints pending: 119,491
docker compose start tidedb-2
# hints pending back to 0 within ~20 s; tidedb --node 127.0.0.1:7080 get during-outage -> still works
# bench: 400,000 requests, 0 errors, p99 4.2 ms
```

## Kubernetes with Helm

```bash
helm install tidedb deploy/helm/tidedb       # image: ghcr.io/andreibadescu/tidedb:<appVersion>
kubectl rollout status statefulset/tidedb
kubectl exec tidedb-0 -- tidedb cluster status
kubectl port-forward svc/tidedb 7070:7070    # then use the tidedb CLI locally
helm test tidedb                             # put/get/delete through the Service
```

### How the chart works

| Piece | Why |
|---|---|
| **StatefulSet** | Each pod (`tidedb-0`, `tidedb-1`, …) keeps its name, DNS name and volume across restarts. A TideDB node's identity lives in its data directory, so this matches. |
| **Headless peer Service** `tidedb-peer` with `publishNotReadyAddresses` | Gives every pod a DNS name: `tidedb-N.tidedb-peer.<ns>.svc.cluster.local`. Pods are not ready until they have joined, so without this the seed would not resolve while the cluster forms. |
| **Advertise and seeds** | Each pod advertises its DNS name. `TIDEDB_SEEDS` is pod 0's name. Pod 0 finds itself in the list and starts the cluster; the others join through it. |
| **`podManagementPolicy: Parallel`** | All pods start at once; non-seeds retry until pod 0 answers. |
| **Probes** | Startup and liveness use `/health/live`, which passes while storage recovers, so a long log replay is not killed. Readiness uses `/health/ready`. |
| **`preStop` sleep (5 s)** | The pod leaves the Service endpoints before the node stops accepting connections. |
| **PodDisruptionBudget** `maxUnavailable: 1` | A node drain never takes two replicas of a key down at once. With replication factor 3, quorum tolerates exactly one. |
| **Security** | Non-root UID 10001, `fsGroup`, read-only root filesystem, no privilege escalation, all capabilities dropped, `RuntimeDefault` seccomp. |
| **NetworkPolicy** (optional) | The peer port only accepts TideDB pods of the same release. The client port is open to everyone, or to `networkPolicy.clientFrom`. |
| **Monitoring** | `prometheus.io/*` pod annotations. Optional ServiceMonitor, PrometheusRule (the alert rules below) and Grafana dashboard ConfigMap (`grafana_dashboard: "1"`). |
| **Volumes** | `persistentVolumeClaimRetentionPolicy: Retain`. Deleting the release or scaling with `kubectl` keeps the data; the operator and the scale-down script delete the volumes of decommissioned pods. |
| **Operator** (optional) | `operator.enabled`: owns the replica count, so lowering `replicaCount` decommissions nodes before their pods are removed. See [Scaling](#scaling). |

Main values (see `values.yaml` for all): `replicaCount`, `image.*`, `cluster.replicationFactor`,
`cluster.vnodes`, `config.*` (WAL sync, timeouts, repair interval, grace period),
`persistence.*`, `resources`, `antiAffinity` (`soft`, `hard` or `none`), `topology.fromNodeLabels`,
`tls.*`, `auth.*`, `operator.*`, `networkPolicy.*`, `serviceMonitor.*`, `prometheusRule.*` and
`grafanaDashboard.*`.

`scripts/check-chart.sh` (part of `./check` and CI) renders the chart with every optional
feature, with TLS and with authentication (each with a generated and with an existing Secret),
with both together, with zones and regions from node labels, and with the operator, and checks
that the settings reach the manifests.

### Zones and regions in the chart

With `topology.fromNodeLabels=true` each TideDB node takes its zone and region from the
Kubernetes node its pod runs on, so the copies of each key go to different zones (see
[Zones](operations.md#zones) and [Regions](operations.md#regions)):

```bash
helm install tidedb deploy/helm/tidedb --set topology.fromNodeLabels=true
```

Cloud providers label nodes with `topology.kubernetes.io/zone` and
`topology.kubernetes.io/region`. Kubernetes 1.35 and later copies those two labels onto each pod
when it is scheduled, and the chart reads them through the downward API into `TIDEDB_ZONE` and
`TIDEDB_REGION`: no ClusterRole, no init container. It also spreads the pods across zones
(`topologySpreadConstraints`, best effort). A pod whose node has no such labels runs without a
zone. With a persistent volume per pod, a pod stays in its volume's zone when it is rescheduled,
so its zone does not change.

Turn it on when you install a release. Existing nodes keep the zone they were created with (none),
so turning it on later makes every pod whose node has a zone label refuse to start. To move a
cluster to zones, install a new release with it on and copy the data across with
[backup and restore](operations.md#backups-and-restore).

Kubernetes copies the labels only once, when the pod is bound to its node, and only if the
node has them at that moment ([kubernetes#143308](https://github.com/kubernetes/kubernetes/issues/143308)).
Clusters where something adds the labels shortly after the node registers (an external cloud
controller manager, Karpenter) have a window of a few seconds in which a pod gets no labels.
Pods that tolerate every taint are the ones bound in that window, so keep `tolerations` narrow
(the default is none). A pod that lost the race starts without a zone or region, and its data
directory pins that. Nodes without a region count as one region, so in a cluster with regions
that node is a region of its own and, with a number as the replication factor, holds a copy of
every key (with a list of regions it refuses to start instead). When the pod is later
rescheduled with the labels, it refuses to start because its zone changed. After installing,
and after adding Kubernetes nodes, check that `tidedb cluster status` shows a zone and region
for every member. To fix a member without them, run `tidedb cluster decommission` in its pod,
wait until pod 0 sees it as `left`, then delete its volume claim (`data-<statefulset>-<n>`)
and its pod: the StatefulSet recreates both, and the new pod takes its node's labels and joins
as a new node.

### TLS

```bash
helm install tidedb deploy/helm/tidedb --set tls.enabled=true
kubectl get secret tidedb-tls -o jsonpath='{.data.ca\.crt}' | base64 -d > tidedb-ca.crt
kubectl port-forward svc/tidedb 7070:7070
tidedb --node https://localhost:7070 --ca-cert tidedb-ca.crt cluster status
```

`tls.enabled=true` runs every node with `TIDEDB_TLS=all`: HTTPS on the client API and mutual TLS
between nodes (see [TLS in operations.md](operations.md#tls)). The certificate, key and CA come
from a Secret with `tls.crt`, `tls.key` and `ca.crt`, mounted read-only at `/etc/tidedb/tls`
and readable only by the TideDB group:

| Value | Meaning |
|---|---|
| `tls.existingSecret` | Name of a Secret you provide, for example from cert-manager. Its certificate must allow server and client authentication and name `*.<release>-tidedb-peer.<namespace>.svc.<clusterDomain>` (every pod), the client Service names (`<fullname>`, `<fullname>.<namespace>.svc`) and `localhost`. |
| empty (default) | The chart creates `<fullname>-tls` with a CA and a certificate for those names (Helm's `genCA` and `genSignedCert`, RSA 2048, `tls.generatedDays`, default 3650). It is created once: upgrades reuse its data, so pods never get a new CA mid-rollout, and it is kept on uninstall (`helm.sh/resource-policy: keep`). Anyone who can read Secrets in the namespace can read its CA key and mint cluster certificates, so production clusters should use `tls.existingSecret`. |

What else changes with TLS:

- Probes use `scheme: HTTPS` (the kubelet does not check the certificate).
- The pods get `TIDEDB_NODE=https://localhost:7070` and `TIDEDB_CA_CERT`, so the image health
  check, `kubectl exec ... tidedb ...` and `scripts/k8s-scale-down.sh` work unchanged.
- The `helm test` pod mounts only `ca.crt` and talks HTTPS to the client Service.
- The ServiceMonitor scrapes over HTTPS, checks the certificate against the CA and the name
  `<fullname>.<namespace>.svc`; the pod annotations add `prometheus.io/scheme: https`.

Switching an existing release to TLS restarts every pod with the new setting; since nodes with
and without TLS cannot talk to each other, expect the cluster to be unavailable until the
rollout finishes (or delete the pods together).

### Authentication

```bash
helm install tidedb deploy/helm/tidedb --set tls.enabled=true --set auth.enabled=true
kubectl get secret tidedb-auth -o jsonpath='{.data.admin-token}' | base64 -d > admin.token
chmod 600 admin.token
TIDEDB_TOKEN_FILE=admin.token tidedb --node https://localhost:7070 --ca-cert tidedb-ca.crt cluster status
```

`auth.enabled=true` requires a token for every client request except the probes (see
[Authentication in operations.md](operations.md#authentication)). It mounts a Secret read-only
at `/etc/tidedb/auth`, readable only by the TideDB group, and sets
`TIDEDB_AUTH_TOKENS=/etc/tidedb/auth/tokens`. Use it together with `tls.enabled`, or the tokens
travel in plain text.

| Value | Meaning |
|---|---|
| `auth.existingSecret` | Name of a Secret you provide, with `tokens` (the token file), `admin-token` (used inside the pods) and, for the ServiceMonitor, `monitor-token`. |
| empty (default) | The chart creates `<fullname>-auth` with an `admin` and a `monitor` token (`tdb_` and 48 random letters and digits) and a token file with their hashes. Like the TLS Secret it is created once, reused as it is on upgrades (including tokens you added) and kept on uninstall. |

What else changes with authentication:

- The pods get `TIDEDB_TOKEN_FILE=/etc/tidedb/auth/admin-token`, so `kubectl exec ... tidedb ...`
  and `scripts/k8s-scale-down.sh` work unchanged. Anyone who can exec into a pod can therefore
  use the admin token, as they could read the data files anyway.
- The `helm test` pod mounts only `admin-token`.
- The ServiceMonitor sends the monitor token (`authorization`, type `Bearer`, from
  `monitor-token`). Annotation-based scrapers (`metrics.podAnnotations`) must be given a monitor
  token in their own scrape configuration.

To add a token for an application, create it with `tidedb token create` and append its line to
the Secret's token file:

```bash
kubectl get secret tidedb-auth -o jsonpath='{.data.tokens}' | base64 -d > tokens
tidedb token create --name app --role write --out app.token >> tokens
kubectl patch secret tidedb-auth --type merge -p "{\"data\":{\"tokens\":\"$(base64 < tokens | tr -d '\n')\"}}"
rm tokens
```

The Secret is mounted as a whole directory, so the kubelet refreshes the file in the pods
(usually within a minute or two) and the nodes pick up the change without a restart; revoking a
token works the same way, by deleting its line. The kind test checks this.

### Upgrades

```bash
helm upgrade tidedb deploy/helm/tidedb --reuse-values --set image.tag=<new>
```

The StatefulSet replaces one pod at a time, from the highest ordinal down, and waits for each to
be ready. While a pod restarts, the other two replicas serve quorum, and hints and repair catch
it up.

### Scaling

Kubernetes scales a StatefulSet in by deleting its highest pods. TideDB would treat that as node
failures: every key those nodes held would be one copy short until someone removed them, and
removing two at once could take the last copies of some keys. A node must be **decommissioned**
first: it hands its data to the nodes that take over its key ranges and leaves the cluster.
With the operator this happens on its own; without it, use the script.

#### With the operator (`operator.enabled=true`)

```bash
helm install tidedb deploy/helm/tidedb --set operator.enabled=true
helm upgrade tidedb deploy/helm/tidedb --reuse-values --set replicaCount=4   # out
helm upgrade tidedb deploy/helm/tidedb --reuse-values --set replicaCount=3   # in, safely
kubectl get tidedbcluster tidedb       # DESIRED, REPLICAS, READY, PHASE
kubectl describe tidedbcluster tidedb  # status message and events
```

The chart deploys a small operator (`tidedb-operator`, from the same image, which contains it
from 0.2.0 on) and a
`TideDBCluster` resource whose `spec.replicas` is `replicaCount`. The operator owns the
StatefulSet's replica count:

- **Out:** it raises the replica count; each new pod streams its share of the data before it
  reports ready. The phase is `ScalingOut` until every pod is ready.
- **In:** it removes one pod at a time, the highest first. It records the pod and its node in
  the resource's status, sends `POST /v1/admin/decommission` to that node, waits until the
  cluster lists it as `left`, lowers the replica count by one and deletes the pod's volume
  claims, so a later scale-out starts a fresh node. The claims are the ones Kubernetes created
  from the StatefulSet's `volumeClaimTemplates`, named `<template>-<statefulset>-<ordinal>`
  (`data-tidedb-3` with this chart); a claim with any other name is never deleted. The phase is
  `ScalingIn`, and events (`Decommissioning`, `PodRemoved`, one `VolumeClaimDeleted` per claim,
  `Decommissioned`) record each step.
- **Waiting:** it starts a decommission only while every pod is ready, every other node is `up`,
  no node is joining or leaving and no rollout is running. Otherwise the phase is `Waiting` and
  the message says why, for example `waiting until node 4f2a9c1e (tidedb-1...) is up; it is
  down`. Whether a down node comes back or is removed for good (`tidedb cluster remove`) is a
  person's decision.
- **Failures:** a decommission that fails (the node stays `up` and keeps its data) is reported
  as a `DecommissionFailed` Warning event and in the message, and retried every 30 seconds.
  Setting `replicaCount` back cancels a scale-in whose node has not started leaving; a node that
  has started leaving is removed anyway, and a scale-out then adds a fresh pod.
- **Restarts:** the operator reads everything again on each pass (every 2 seconds while busy,
  30 when stable), and the node finishes a decommission even if the operator that asked goes
  away, so restarting the operator at any point is safe.
- **Concurrent changes:** every object in Kubernetes has a `resourceVersion` that changes with
  every change to it. The operator's status writes and replica-count changes carry the version
  it read, so the API server refuses them (`409 Conflict`) if the object changed in between:
  someone raised `replicaCount` just as the operator was about to record a decommission, ran
  `kubectl scale`, or a second operator from an interrupted upgrade is still running. The
  operator then drops that step, logs `a write was refused; looking again` and starts a new
  pass half a second later from fresh data. Because it records a decommission before it sends
  the request, a refused record means the request is never sent.
- **Health:** the operator serves `GET /health/live` and `GET /health/ready` on port 8080.
  Live fails only when a pass has been running for more than 5 minutes (stuck), and Kubernetes
  then restarts the operator, which is safe. Ready fails before the first pass and after a
  failed one (for example without the CRD, its resource or its rights), with the error in the
  answer, so `kubectl get deployment tidedb-operator` shows whether the operator can work.
  Down nodes do not make it unready: the resource's status reports them.

On upgrade the chart renders the StatefulSet's live replica count (Helm's `lookup`), so Helm
itself never removes a pod; it only changes the `TideDBCluster`. `kubectl scale tidedbcluster
tidedb --replicas=N` and autoscalers work too (the resource has a scale subresource), but the
next `helm upgrade` sets `replicaCount` again. Scaling the StatefulSet directly is undone: the
operator scales it back to `spec.replicas`.

What the operator may do (a Role in the release's namespace):

| Resource | Verbs | Why |
|---|---|---|
| `tidedbclusters` (only the release's) | get, list, watch | read the wanted state |
| `tidedbclusters/status` (only the release's) | get, patch | report |
| `statefulsets` (only the release's) | get, list, watch | read replicas, readiness and selector |
| `statefulsets/scale` (only the release's) | get, patch | change only the replica count, never the pod template |
| `persistentvolumeclaims` | list, delete | delete the volume claim of a pod it removed (and no other) |
| `events` (`events.k8s.io`) | create, patch | report steps on the resource |

It reads no Secrets: the chart mounts only `ca.crt` (with `tls.enabled`) and only `admin-token`
(with `auth.enabled`) into its pod, and it reads the token again for every request, so a rotated
admin token works without a restart. It runs as one replica with the `Recreate` strategy (never
two at once), with the nodes' security settings, and the NetworkPolicy lets it reach the client
port. Its flags and environment variables (`tidedb-operator run --help`):

| Flag | Environment variable | Meaning |
|---|---|---|
| `--cluster` | `TIDEDB_OPERATOR_CLUSTER` | the TideDBCluster to manage |
| `--namespace` | `POD_NAMESPACE` | its namespace (default: the service account's) |
| `--node` | `TIDEDB_NODE` | the client Service, such as `https://tidedb.db.svc:7070` |
| `--ca-cert` | `TIDEDB_CA_CERT` | CA certificate for HTTPS |
| `--token-file` | `TIDEDB_TOKEN_FILE` | file with an admin token |
| `--pod-name` | `POD_NAME` | shown in events |
| `--health-listen` | `TIDEDB_OPERATOR_HEALTH_LISTEN` | address of `/health/live` and `/health/ready` (default `127.0.0.1:8080`; the chart sets `0.0.0.0:8080`) |
| `--log-format`, `--log-level` | `TIDEDB_LOG_FORMAT`, `TIDEDB_LOG_LEVEL` | as for the nodes |

**The CRD.** The `TideDBCluster` definition is in the chart's `crds/` directory (generated by
`tidedb-operator crd`; a test keeps the copy identical). Helm installs it with the first release
that needs it and never upgrades or deletes it, so uninstalling one release cannot delete other
releases' resources. Installing it needs the right to create CRDs (cluster-wide); without the
operator, `helm install --skip-crds` needs only namespace rights. After a TideDB upgrade that
changes the CRD, apply it yourself: `kubectl apply -f deploy/helm/tidedb/crds/`.

**Switching an existing release to the operator** with `helm upgrade --set operator.enabled=true`
keeps the current replica count and starts the operator; nothing restarts.

#### Without the operator

- **Out:**

  ```bash
  helm upgrade tidedb deploy/helm/tidedb --reuse-values --set replicaCount=4
  ```

  The new pod streams its share of the data before it reports ready.
- **In:**

  ```bash
  scripts/k8s-scale-down.sh tidedb 3 -n <namespace>
  helm upgrade tidedb deploy/helm/tidedb --reuse-values --set replicaCount=3
  ```

  Never just lower the replica count. The script does it properly:
  1. For each pod above the target, it runs `tidedb cluster decommission` in that pod, which
     hands its data to the new owners.
  2. It waits until pod 0 sees the node as `left`.
  3. It scales the StatefulSet down and deletes the removed pods' volumes, so a later scale-out
     starts them as fresh nodes.

  A decommissioned pod that Kubernetes restarts before it is removed stays alive but not ready,
  instead of crash-looping. A pod removed outside the operator and the script (`kubectl scale`)
  keeps its volume claim; delete `data-<statefulset>-<n>` only once its node is `left`, or a
  later scale-out brings the old node back with its data, which is what you want if it was not
  decommissioned.

### Uninstall

```bash
helm uninstall tidedb
kubectl delete pvc -l app.kubernetes.io/instance=tidedb    # deletes all data
```

### End-to-end test on kind

`scripts/k8s-e2e.sh` (`--keep` leaves the cluster running; CI uses `--reuse-cluster
--skip-build`) runs these steps. It needs a kind cluster, so it runs in CI, and locally only in the
disposable test VM (`scripts/vm-check k8s`, see the README's Development section). With `--tls`
it installs the chart with `tls.enabled=true`, gives the client pod the generated CA, checks that
plain HTTP to the Service is refused, runs every step over HTTPS, and at the end checks that the
generated Secret was not changed by the upgrades. With `--auth` it installs with
`auth.enabled=true`, gives the client pod the generated admin and monitor tokens, checks that a
request without a token gets `401` and that the monitor token can read metrics but not write
(`403`), adds a new token to the Secret's token file and waits until every pod accepts it
without a restart, checks that the refusals were counted, and at the end that the token Secret (with
the added token) was not changed by the upgrades. With `--operator` it installs with
`operator.enabled=true`, checks that the API server refuses `replicas: 0` and refuses status and
scale patches that carry an old `resourceVersion` (server-side dry runs), and scales with
`helm upgrade` alone (see step 7); at the end the operator pod must have both probes, be ready
and not have restarted. `scripts/vm-check k8s-secure` and the second CI job run
`--tls --auth --operator`; the plain run keeps testing the scale-down script. Metrics are read
with `tidedb metrics` inside each pod, which works in every mode (the API server's pod proxy
would drop the token):

1. Create a kind cluster, label its node with zone `kind-a` and region `kind`, then build the
   image and load it.
2. Install the chart with the NetworkPolicy on and `topology.fromNodeLabels=true`, then run
   `helm test`.
3. Start an in-cluster client pod, then check cluster status (every member in zone `kind-a` of
   region `kind`) and a put/get through the Service.
4. With `--auth`: check the refused requests, then add a token to the Secret and wait until
   every pod accepts it, without a restart.
5. Delete `tidedb-1` while writing at quorum. Every write must succeed, the hints must drain,
   and every write must be readable.
6. Run a `kubectl rollout restart` while a writer and a benchmark run. Nothing acknowledged may
   be lost.
7. Scale out to 4, then in to 3 with the script. Expect 3 `up` and 1 `left`, with the data
   still readable. With `--operator`: `helm upgrade --set replicaCount=4`, then
   `replicaCount=3` while a client writes at quorum. The manifest Helm applied must keep the
   StatefulSet at 4 (the live count) and set the TideDBCluster to 3; the operator must reach
   `Stable` with 3 replicas, delete the volume claim of `tidedb-3` and record its events; no
   write may fail and every acknowledged write must be readable. The operator pod must still be
   ready, with no restart.
8. Check the metrics of every pod.

Run on 2026-12-14 (kind v0.33.0, Kubernetes v1.37.0, one node, Docker VM with 2 CPUs and
2 GB), passed in 142 s:

| Step | Result |
|---|---|
| Install + `helm test` | 3 pods ready 8 s after install; round trip at `all` ok |
| Delete a pod while writing | 300 writes, **0 failed**; 33 hints delivered to the recreated pod; all 300 readable |
| Rolling restart under load | 2,273 writes during the rollout, **0 failed, 0 lost** |
| Scale out to 4 | 4 members `up`, ring shares about 24–26% each |
| Scale in to 3 | decommission handed over 760 records; 3 `up`, 1 `left`; all data readable |
| Metrics | `tidedb_cluster_members{status="up"}` is 3 on each of the 3 pods |

A second run on a fresh cluster with the final image (after the security-update fix) also
passed, in 139 s: 300/300 writes during the pod deletion, 2,796 writes during the rolling
restart with 0 failed and 0 lost, and scale out and in passed.

Run on 2026-12-15 with TLS (`scripts/vm-check all`: kind v0.33.0, Kubernetes v1.37.0, in the
4-CPU, 6 GiB test VM). Both modes passed one after the other on fresh kind clusters:

| Step | Plain (148 s) | TLS (174 s) |
|---|---|---|
| Install + `helm test` | round trip at `all` ok | round trip at `all` over HTTPS ok; plain HTTP to the Service refused (`invalid HTTP version parsed`) |
| Delete a pod while writing | 300 writes, **0 failed**; 26 hints delivered; all readable | 300 writes, **0 failed**; 33 hints delivered; all readable |
| Rolling restart under load | 9,926 writes, **0 failed, 0 lost** | 2,783 writes, **0 failed, 0 lost** |
| Scale out to 4, in to 3 | 204 records handed over; 3 `up`, 1 `left` | 791 records handed over; 3 `up`, 1 `left` |
| Metrics (pod proxy) | 9 `up` members summed over pods | 9 `up` members; 0 failed peer handshakes; generated Secret unchanged by the upgrades |

Run on 2026-12-15 with TLS and authentication (`scripts/vm-check all`, then `scripts/vm-check
k8s-secure` after a fix to the test itself; same versions and test VM):

| Step | Plain (152 s) | TLS and authentication (239 s) |
|---|---|---|
| Install + `helm test` | round trip at `all` ok | round trip at `all` over HTTPS with the admin token ok; plain HTTP refused |
| Authentication | | no token: `unauthorized (401)`; monitor token: metrics yes, put `forbidden (403)`; both counted; a token added to the Secret accepted by all 3 pods after 89 s, no pod restarted; TLS key mounted as owner 0, group 10001, mode 440 and accepted |
| Delete a pod while writing | 300 writes, **0 failed**; 36 hints delivered; all readable | 300 writes, **0 failed**; 51 hints delivered; all readable |
| Rolling restart under load | 10,879 writes, **0 failed, 0 lost** | 6,043 writes, **0 failed, 0 lost** |
| Scale out to 4, in to 3 | 177 records handed over; 3 `up`, 1 `left` | 736 records handed over; 3 `up`, 1 `left` |
| Metrics (`tidedb metrics` in the pods) | 9 `up` members summed over pods | 9 `up` members; 0 failed peer handshakes; token file valid on 3 pods; both generated Secrets (the token Secret with the added token) unchanged by the upgrades |

Run on 2026-12-15 with the operator (`scripts/vm-check all`; same versions and test VM):

| Step | Plain (151 s) | TLS, authentication and the operator (217 s) |
|---|---|---|
| Install + `helm test` | round trip at `all` ok | round trip over HTTPS with the admin token ok; the operator ready and the TideDBCluster `Stable` with 3 replicas; `replicas: 0` refused by the API server |
| Authentication | | no token `401`, monitor token cannot write (`403`), both counted; a token added to the Secret accepted by all 3 pods after 80 s without restarts |
| Delete a pod while writing | 300 writes, **0 failed**; 24 hints delivered; all readable | 300 writes, **0 failed**; 63 hints delivered; all readable |
| Rolling restart under load | 11,142 writes, **0 failed, 0 lost** | 4,327 writes, **0 failed, 0 lost** |
| Scale out to 4 | `helm upgrade --set replicaCount=4`: 4 `up` | `helm upgrade --set replicaCount=4`: the operator raised the StatefulSet (`ScalingOut` event), 4 `up` |
| Scale in to 3 | the script: 729 records handed over; 3 `up`, 1 `left` | `helm upgrade --set replicaCount=3` alone, while writing: Helm applied the StatefulSet at 4 and the TideDBCluster at 3; the operator decommissioned `tidedb-3` (1,170 records handed over), removed it and deleted `data-tidedb-3` in 10 s; 446 writes, **0 failed, 0 lost**; events `Decommissioning`, `PodRemoved`, `VolumeClaimDeleted`, `Decommissioned`; 3 `up`, 1 `left` |
| Metrics | 9 `up` members summed over pods | 9 `up` members; 0 failed peer handshakes; token file valid on 3 pods; generated Secrets unchanged |

Run again on 2026-12-15 after the operator was hardened (`scripts/vm-check k8s-secure`), passed in
232 s: the operator was ready (its readiness probe now gates the rollout), the API server
refused a status patch and a scale patch carrying an old `resourceVersion`, the operator scaled
in from 4 to 3 in 10 s (1,203 records handed over; 433 writes, **0 failed, 0 lost**), and its
pod was still ready with both probes and no restart at the end.

## Metrics reference

Every node serves `GET /metrics` on its client port, in the Prometheus text format (version
0.0.4). The format is checked with `promtool check metrics`.

| Metric | Type | Labels | Meaning |
|---|---|---|---|
| `tidedb_requests_total` | counter | `op` (put/get/delete/scan, one scan page), `status` (ok or error code) | client requests this node coordinated |
| `tidedb_request_duration_seconds` | histogram | `op` | latency of those requests (0.5 ms … 10 s buckets) |
| `tidedb_replica_requests_total` | counter | `kind` (write/read/scan), `result` (ok/error) | requests to replicas, including this node |
| `tidedb_hints_stored_total` | counter | | hints stored for unreachable replicas |
| `tidedb_hints_delivered_total` | counter | | hints delivered after the replica came back |
| `tidedb_hints_dropped_total` | counter | | hints dropped (expired or hint file full) |
| `tidedb_hints_pending` | gauge | | hints waiting for delivery |
| `tidedb_read_repairs_total` | counter | | stale replicas fixed by read repair |
| `tidedb_repair_ranges_compared_total` | counter | | (range, peer) pairs compared by anti-entropy |
| `tidedb_repair_records_transferred_total` | counter | | records copied by anti-entropy |
| `tidedb_gossip_rounds_total` | counter | | gossip rounds |
| `tidedb_clock_drift_warnings_total` | counter | | received timestamps further ahead than `--max-clock-drift-ms` |
| `tidedb_tls_handshake_failures_total` | counter | `api` (client/peer) | failed or timed-out TLS handshakes; only for APIs that use TLS (0 until the first failure) |
| `tidedb_auth_failures_total` | counter | `reason` (missing/invalid/forbidden) | client requests refused by authentication; only with `--auth-tokens` |
| `tidedb_auth_token_file_valid` | gauge | | 1 while the latest token file is in use, 0 while a changed file that could not be loaded is ignored; only with `--auth-tokens` |
| `tidedb_cluster_members` | gauge | `status` (up/down/joining/leaving/left) | members by status, as this node sees them |
| `tidedb_ring_share_ratio` | gauge | | share of the ring this node is primary for (0–1) |
| `tidedb_ready` | gauge | | 1 when ready to serve |
| `tidedb_node_info` | gauge | `node_id`, `cluster`, `version` | always 1 |
| `tidedb_process_start_time_seconds` | gauge | | process start time (Unix seconds) |
| `tidedb_storage_sstables` | gauge | | live SSTables |
| `tidedb_storage_memtable_bytes` | gauge | | bytes in the active memtable |
| `tidedb_storage_disk_bytes` | gauge | | total size of live SSTables |
| `tidedb_storage_flushes_total` | counter | | memtable flushes |
| `tidedb_storage_compactions_total` | counter | | compactions |
| `tidedb_storage_bloom_skips_total` | counter | | SSTable lookups skipped by bloom filters |
| `tidedb_storage_sstable_reads_total` | counter | | SSTable lookups that read a block |
| `tidedb_storage_tombstones_purged_total` | counter | | tombstones purged after the grace period |

Useful queries:

```promql
sum by (op) (rate(tidedb_requests_total[1m]))                                        # traffic
histogram_quantile(0.99, sum by (le, op) (rate(tidedb_request_duration_seconds_bucket[5m])))  # p99
max(tidedb_cluster_members{status="down"})                                           # anyone down?
```

## Alerts and runbooks

The rules live in `deploy/prometheus/alerts.yml`. Compose loads them, and the chart ships them as
an optional PrometheusRule. Every alert links to the matching section below.

### Runbook: TideDBNodeDown

Prometheus cannot scrape a node for 1 minute (critical).

- **Impact:** with replication factor 3, quorum still works with one node down. A second node
  down makes some keys unavailable at quorum.
- **Check:**
  - `docker compose ps` or `kubectl get pods -l app.kubernetes.io/name=tidedb`
  - the node's logs
  - `kubectl describe pod` for OOM kills or scheduling problems
- **Fix:** restart the node. It recovers from its write-ahead log and hints catch it up. If its
  disk is lost for good, follow *Remove a dead node* in operations.md.

### Runbook: TideDBMemberDown

A node sees a peer as down for 2 minutes (warning). Often this fires together with
TideDBNodeDown. If it fires alone, the peer is reachable by Prometheus but not by other nodes.

- **Check:** the network between nodes. Port 7071 must be open between all nodes; look at
  NetworkPolicies and firewalls. Also run `tidedb cluster status` on several nodes.
- **Fix:** restore peer connectivity. Hints accumulate in the meantime (see
  TideDBHintBacklog).

### Runbook: TideDBNotReady

A node has been running but not ready for 5 minutes (warning).

- **Check the logs for the cause:**
  - `waiting for a seed node to answer`: the seed is unreachable or misconfigured
    (`TIDEDB_SEEDS`, DNS).
  - `refused this node`: a cluster name, replication factor or vnodes mismatch, or the node was
    removed.
  - `was decommissioned`: expected until its pod is removed. The operator removes it within
    seconds; without the operator, finish the scale-down.
- **Fix:** correct the configuration, or wipe and rejoin a removed node.

### Runbook: TideDBHighErrorRate

More than 5% of requests fail with server-side errors for 5 minutes (critical).

- **Check:** which status dominates: `sum by (status) (rate(tidedb_requests_total[5m]))`.
  - `insufficient_replicas`: too many nodes down for the consistency level.
  - `timeout`: nodes overloaded or slow disks.
  - `internal`: look at the logs.
- **Fix:** bring nodes back. Clients that can accept weaker guarantees can use `one`. Add capacity
  if the cluster is overloaded.

### Runbook: TideDBHighLatency

The p99 latency of an operation stays above 500 ms for 10 minutes (warning).

- **Check:**
  - disk latency: durable writes wait for fsync
  - CPU throttling: `resources.limits`
  - compactions: `tidedb_storage_compactions_total`, `tidedb_storage_sstables`
  - a slow or flapping peer: replica errors
- **Fix:** give the nodes faster disks or more CPU, or add nodes. If the business accepts
  losing the last 100 ms of writes in a power cut, use `--wal-sync interval`.

### Runbook: TideDBHintBacklog

More than 1,000 hints are pending and still growing after 15 minutes (warning). A replica has
been unreachable for a long time.

- **Check:** which node the hints target. Look for `hint delivery failed` in the logs of the
  node holding them.
- **Fix:** bring the target back. If it is gone for good, remove it: its hints are then dropped,
  and repair restores the replicas. Hints older than `--max-hint-window-secs` are dropped
  anyway; run `tidedb cluster repair` once the node is back.

### Runbook: TideDBClockDrift

A node received timestamps more than `--max-clock-drift-ms` ahead of its clock (warning).

- **Impact:** last-write-wins trusts timestamps. A node whose clock runs ahead wins conflicts it
  should lose.
- **Check:** NTP or chrony on every host (`timedatectl`, `chronyc tracking`). Find the node
  whose clock is ahead.
- **Fix:** fix time synchronization. No data repair is needed. The hybrid logical clocks keep
  ordering consistent; the risk is only that writes from the fast node win.

## CI/CD

`.github/workflows/ci.yml`:

| Job | Runs on | What it does |
|---|---|---|
| `check` | PRs, pushes | `cargo fmt --check`, clippy `-D warnings`, `cargo test --workspace`, dependency-age check against the date of the last `Cargo.lock` change, `scripts/check-monitoring.sh` |
| `helm` | PRs, pushes | `helm lint --strict`, render with every option, assert the security settings |
| `image` | PRs, pushes | build (GitHub Actions cache), Trivy scan that fails on fixable critical/high findings, then on `main` and `v*` tags push to `ghcr.io/<owner>/tidedb` with SBOM and provenance attestations |
| `e2e` | PRs, pushes | build the image, create a kind cluster (pinned node image), run `scripts/k8s-e2e.sh --reuse-cluster --skip-build`, dump pods and logs on failure |
| `chaos` | nightly 03:17 UTC, manual | `cargo test --release -p tidedb-node --test chaos -- --ignored` with `CHAOS_SECS=120` (the log prints the seed) |

**Supply chain:**

- Every action is pinned to a 40-character commit SHA, with its version in a comment.
- The default token permission is `contents: read`; only the image job gets `packages: write`.
- Tool versions (kind, its node image, Helm, Trivy) are pinned, and all were released at least
  7 days before adoption.
- The workflow passes `actionlint` (run from its pinned Docker image, including shellcheck):

```bash
docker run --rm -v "$PWD:/repo" -w /repo rhysd/actionlint@sha256:b1934ee5f1c509618f2508e6eb47ee0d3520686341fec936f3b79331f9315667
```

**Running on GitHub:** the pipeline runs at <https://github.com/andreibadescu/tidedb/actions>.
On 2026-12-14 every job passed on GitHub's runners in about 10 minutes (check, Helm and
monitoring lint, end-to-end on kind, image build, scan and publish), and a manual run of the
chaos job survived 120 s of random crashes: 77 crashes and stops, 954,433 acknowledged writes,
all read back. Images are public at `ghcr.io/andreibadescu/tidedb`.

Releases: `git tag -s vX.Y.Z && git push --tags` publishes `:X.Y.Z` and `:X.Y` for both
architectures. The chart's default image tag is its `appVersion`.

**Every job's commands run locally:**

| Job | Local command |
|---|---|
| `check` | `scripts/dev ./check` (and `scripts/dev --net ./check security` for the dependency-age rule) |
| `helm` | `scripts/dev ./check style` runs `helm lint --strict deploy/helm/tidedb` |
| `image` | `docker buildx build .` plus the Trivy command above |
| `e2e` | `scripts/vm-check k8s` (runs `scripts/k8s-e2e.sh` in the disposable test VM) |
| `chaos` | `scripts/dev cargo test -p tidedb-node --test chaos -- --ignored` |
