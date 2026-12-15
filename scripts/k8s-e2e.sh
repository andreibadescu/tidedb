#!/usr/bin/env bash
# End-to-end test of the TideDB Helm chart on a local kind cluster.
#
#   scripts/k8s-e2e.sh [--reuse-cluster] [--keep] [--skip-build] [--tls] [--auth] [--operator]
#
#   --reuse-cluster  use the current kubectl context instead of creating a kind cluster (CI)
#   --keep           leave the cluster running afterwards
#   --skip-build     use an existing tidedb:e2e image
#   --tls            install with tls.enabled=true: every step talks HTTPS to the nodes
#   --auth           install with auth.enabled=true: every step sends a token
#   --operator       install with operator.enabled=true: scale with helm upgrade alone
#
# Steps: build the image, load it into kind, label its node with a zone and a region, install the
# chart (taking each pod's zone and region from it), run `helm test`, check the zones, then check
# reads and writes through the Service, (with --auth) refused requests and a token added
# without restarts, recovery from a deleted pod, a rolling restart under load, scaling out to 4
# and back in to 3 (with the scale-down script, or with --operator through helm upgrade while a
# client writes, checking the operator's probes and that the API server refuses writes based on
# an old resourceVersion), and the metrics of every pod (read with `tidedb metrics` inside the
# pods).
# The single-quoted scripts run inside the client pod and expand there.
# shellcheck disable=SC2016
set -euo pipefail
cd "$(dirname "$0")/.."

CLUSTER=${KIND_CLUSTER:-tidedb-e2e}
# The same digest-pinned node image as CI (KIND_NODE_IMAGE in .github/workflows/ci.yml).
NODE_IMAGE=${KIND_NODE_IMAGE:-kindest/node:v1.37.0@sha256:a1ed56cfb0e7b93589bdf97c8cd566405a265939e3620fc4f5de89adff580ae5}
NS=tidedb-e2e
RELEASE=tidedb
IMAGE=tidedb:e2e
REUSE=false KEEP=false BUILD=true TLS=false AUTH=false OPERATOR=false
for arg in "$@"; do
  case $arg in
    --reuse-cluster) REUSE=true ;;
    --keep) KEEP=true ;;
    --skip-build) BUILD=false ;;
    --tls) TLS=true ;;
    --auth) AUTH=true ;;
    --operator) OPERATOR=true ;;
    *) sed -n '2,18p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
  esac
done
SCHEME=http
$TLS && SCHEME=https
# The client Service, as the CLI in the client pod addresses it.
NODE=$SCHEME://$RELEASE:7070

STARTED=$(date +%s)
step() { printf '\n==> [%3ss] %s\n' "$(($(date +%s) - STARTED))" "$*"; }
fail() {
  echo "FAIL: $*" >&2
  k get pods -o wide >&2 || true
  if $OPERATOR; then
    k get tidedbcluster "$RELEASE" -o yaml >&2 || true
    k logs "deployment/$RELEASE-operator" --tail 50 >&2 || true
  fi
  exit 1
}
k() { kubectl -n "$NS" "$@"; }
cli() { k exec tidedb-client -- tidedb --node "$NODE" "$@"; }
members() { # number of members with the given status, as seen through the Service
  cli cluster status --json | python3 -c 'import json,sys; print(sum(m["status"]==sys.argv[1] for m in json.load(sys.stdin)["members"]))' "$1"
}
wait_members() { # status count timeout_s
  for _ in $(seq 1 "$3"); do [[ $(members "$1" 2>/dev/null) == "$2" ]] && return 0; sleep 1; done
  fail "expected $2 members '$1', got $(members "$1")"
}
# Metrics are read with the CLI inside each pod, which has the node address, the CA and the
# admin token in its environment. (The API server's pod proxy would drop an Authorization
# header, so it cannot reach /metrics on a node that requires a token.)
scrape() { k exec "$1" -c tidedb -- tidedb metrics; }
scrape_all() { # sum of a metric over all running pods
  local total=0 v
  for pod in $(k get pods -l app.kubernetes.io/name=tidedb -o jsonpath='{.items[*].metadata.name}'); do
    v=$(scrape "$pod" 2>/dev/null | awk -v m="$1" '$1==m {print $2}')
    total=$(python3 -c "print(int(float('${total}')+float('${v:-0}')))")
  done
  echo "$total"
}

if ! $REUSE; then
  step "kind cluster $CLUSTER"
  kind get clusters 2>/dev/null | grep -qx "$CLUSTER" || kind create cluster --name "$CLUSTER" --image "$NODE_IMAGE" --wait 180s
  kubectl config use-context "kind-$CLUSTER" >/dev/null
fi
if $BUILD; then
  step "build image $IMAGE"
  docker buildx build --load -t "$IMAGE" . >/tmp/tidedb-e2e-build.log 2>&1 || { tail -30 /tmp/tidedb-e2e-build.log; fail "image build"; }
fi
if ! $REUSE || kind get clusters 2>/dev/null | grep -qx "$CLUSTER"; then
  step "load image into kind"
  kind load docker-image "$IMAGE" --name "$CLUSTER" >/dev/null
fi

# Kubernetes copies these node labels onto pods scheduled afterwards; the chart reads them as
# each node's zone and region (topology.fromNodeLabels).
kubectl label nodes --all --overwrite topology.kubernetes.io/zone=kind-a topology.kubernetes.io/region=kind >/dev/null
step "install the chart (3 replicas, NetworkPolicy on, zones from node labels, TLS $TLS, authentication $AUTH, operator $OPERATOR)"
kubectl create namespace "$NS" --dry-run=client -o yaml | kubectl apply -f - >/dev/null
helm upgrade --install "$RELEASE" deploy/helm/tidedb -n "$NS" --wait --timeout 5m \
  --set image.repository=tidedb --set image.tag=e2e --set image.pullPolicy=Never \
  --set networkPolicy.enabled=true --set resources.requests.cpu=50m --set tls.enabled="$TLS" \
  --set auth.enabled="$AUTH" --set operator.enabled="$OPERATOR" --set topology.fromNodeLabels=true
k get pods -o wide
if $TLS; then
  # The generated Secret must survive every later upgrade unchanged.
  SECRET_SUM=$(k get secret "$RELEASE-tls" -o jsonpath='{.data}' | sha256sum)
fi

step "helm test"
helm test "$RELEASE" -n "$NS" --logs | tail -12

step "client pod"
k delete pod tidedb-client --ignore-not-found --wait >/dev/null
client_env=(--env TIDEDB_CA_CERT=/tmp/ca.crt)
$AUTH && client_env+=(--env TIDEDB_TOKEN_FILE=/tmp/admin.token)
k run tidedb-client --image "$IMAGE" --image-pull-policy Never --restart Never \
  "${client_env[@]}" --command -- sleep 7200 >/dev/null
k wait --for=condition=Ready pod/tidedb-client --timeout 120s >/dev/null
if $AUTH; then
  for role in admin monitor; do
    k get secret "$RELEASE-auth" -o jsonpath="{.data.$role-token}" | base64 -d |
      k exec -i tidedb-client -- sh -c "umask 077 && cat > /tmp/$role.token"
  done
fi
if $TLS; then
  k get secret "$RELEASE-tls" -o jsonpath='{.data.ca\.crt}' | base64 -d | k exec -i tidedb-client -- sh -c 'cat > /tmp/ca.crt'
  plain=$(k exec tidedb-client -- tidedb --node "$RELEASE:7070" health 2>&1) && fail "plain HTTP was answered by a TLS node"
  echo "plain HTTP to the TLS Service: refused ($plain)"
fi
wait_members up 3 30
cli cluster status
cli put e2e:hello world --consistency all >/dev/null 2>&1
[[ $(cli get e2e:hello --consistency all) == world ]] || fail "put/get through the Service"
echo "put/get through the Service: ok"
located=$(cli cluster status --json | python3 -c 'import json,sys; print(sum((m["zone"], m["region"]) == ("kind-a", "kind") for m in json.load(sys.stdin)["members"]))')
[[ $located == 3 ]] || fail "expected 3 members in zone kind-a of region kind, got $located"
echo "zones and regions from node labels: ok"

# The TideDBCluster's phase, replica count and the pod being removed (empty when none).
cluster_state() { k get tidedbcluster "$RELEASE" -o jsonpath='{.status.phase} {.status.replicas} {.status.decommissioning.pod}'; }
wait_cluster() { # "phase replicas" timeout_s
  for _ in $(seq 1 "$2"); do [[ $(cluster_state 2>/dev/null) == "$1 " ]] && return 0; sleep 1; done
  fail "expected the TideDBCluster to be '$1', got '$(cluster_state)'"
}
if $OPERATOR; then
  step "operator"
  k rollout status "deployment/$RELEASE-operator" --timeout 120s
  wait_cluster "Stable 3" 60
  k get tidedbcluster "$RELEASE"
  refused=$(k patch tidedbcluster "$RELEASE" --type merge -p '{"spec":{"replicas":0}}' --dry-run=server 2>&1) &&
    fail "the API server accepted replicas: 0"
  grep -q "should be greater than or equal to 1" <<<"$refused" || fail "replicas: 0 refused for another reason: $refused"
  echo "replicas: 0 refused by the API server ($(grep -o 'spec.replicas[^"]*' <<<"$refused" | head -1))"
  # The operator's writes carry the resourceVersion it read; the API server must refuse writes
  # based on an old one. Server-side dry runs: nothing changes even if one were accepted.
  for sub in status scale; do
    case $sub in
      status) object=tidedbcluster/$RELEASE patch='{"metadata":{"resourceVersion":"1"},"status":{"message":"stale"}}' ;;
      scale) object=statefulset/$RELEASE patch='{"metadata":{"resourceVersion":"1"},"spec":{"replicas":3}}' ;;
    esac
    refused=$(k patch "$object" --subresource "$sub" --type merge -p "$patch" --dry-run=server 2>&1) &&
      fail "the API server accepted a $sub patch with a stale resourceVersion"
    grep -q "the object has been modified" <<<"$refused" || fail "stale $sub patch refused for another reason: $refused"
    echo "stale $sub patch on $object refused: $(grep -o 'Operation cannot be fulfilled on [^:]*' <<<"$refused")"
  done
fi

if $AUTH; then
  step "authentication"
  refused=$(k exec tidedb-client -- sh -c 'unset TIDEDB_TOKEN_FILE; tidedb --node '"$NODE"' get e2e:hello 2>&1') &&
    fail "a request without a token was answered"
  grep -q "unauthorized (401)" <<<"$refused" || fail "no token: expected 401, got: $refused"
  echo "without a token: refused ($refused)"
  refused=$(k exec tidedb-client -- tidedb --node "$NODE" --token-file /tmp/monitor.token put e2e:hello changed 2>&1) &&
    fail "the monitor token could write"
  grep -q "forbidden (403)" <<<"$refused" || fail "monitor token: expected 403, got: $refused"
  [[ $(cli get e2e:hello --consistency all) == world ]] || fail "the refused write changed the value"
  k exec tidedb-client -- tidedb --node "$NODE" --token-file /tmp/monitor.token metrics | grep -q '^tidedb_ready 1' ||
    fail "the monitor token cannot read metrics"
  echo "monitor token: metrics yes, writes no ($refused)"
  # Counted now: the rolling restart below starts the nodes with fresh counters.
  missing=$(scrape_all 'tidedb_auth_failures_total{reason="missing"}')
  forbidden=$(scrape_all 'tidedb_auth_failures_total{reason="forbidden"}')
  [[ $missing -ge 1 && $forbidden -ge 1 ]] || fail "refused requests are not counted (missing $missing, forbidden $forbidden)"
  echo "refused requests counted over pods: missing $missing, forbidden $forbidden"
  # A new token, added to the Secret's token file, must work on every pod without a restart.
  line=$(k exec tidedb-client -- tidedb token create --name e2e-reader --role read --out /tmp/reader.token)
  restarts=$(k get pods -l app.kubernetes.io/name=tidedb -o jsonpath='{range .items[*]}{.metadata.uid}/{.status.containerStatuses[0].restartCount} {end}')
  tokens=$(k get secret "$RELEASE-auth" -o jsonpath='{.data.tokens}' | base64 -d)
  printf '%s\n%s\n' "$tokens" "$line" | base64 | tr -d '\n' >/tmp/tidedb-e2e-tokens.b64
  k patch secret "$RELEASE-auth" --type merge -p "{\"data\":{\"tokens\":\"$(cat /tmp/tidedb-e2e-tokens.b64)\"}}" >/dev/null
  added=$(date +%s)
  for i in 0 1 2; do
    pod_node=$SCHEME://$RELEASE-$i.$RELEASE-peer.$NS.svc:7070
    for _ in $(seq 1 120); do
      k exec tidedb-client -- tidedb --node "$pod_node" --token-file /tmp/reader.token get e2e:hello >/dev/null 2>&1 && break
      sleep 2
    done
    [[ $(k exec tidedb-client -- tidedb --node "$pod_node" --token-file /tmp/reader.token get e2e:hello) == world ]] ||
      fail "$RELEASE-$i does not accept the added token"
  done
  [[ $(k get pods -l app.kubernetes.io/name=tidedb -o jsonpath='{range .items[*]}{.metadata.uid}/{.status.containerStatuses[0].restartCount} {end}') == "$restarts" ]] ||
    fail "pods were restarted to pick up the token"
  echo "token added to the Secret: accepted by all 3 pods after $(($(date +%s) - added)) s, no pod restarted"
  # The generated Secret, with the added token, must survive every later upgrade unchanged.
  AUTH_SUM=$(k get secret "$RELEASE-auth" -o jsonpath='{.data}' | sha256sum)
fi
if $TLS; then
  # The key is mounted from the Secret as root:fsGroup with mode 0440; the node accepted it.
  echo "TLS key in the pod: $(k exec "$RELEASE-0" -c tidedb -- stat -L -c 'owner %u, group %g, mode %a' /etc/tidedb/tls/tls.key)"
fi

step "delete a pod while writing at quorum"
k exec tidedb-client -- sh -c '
  ok=0; failed=0
  for i in $(seq 1 300); do
    if tidedb --node '"$NODE"' put del-$i v$i --consistency quorum 2>/dev/null; then ok=$((ok+1)); else failed=$((failed+1)); fi
    sleep 0.02
  done
  echo "writes acknowledged: $ok, failed: $failed"' >/tmp/tidedb-e2e-del.log 2>&1 &
WRITER=$!
sleep 1
old_uid=$(k get pod "$RELEASE-1" -o jsonpath='{.metadata.uid}')
k delete pod "$RELEASE-1" --wait=false
wait $WRITER
cat /tmp/tidedb-e2e-del.log
grep -q "failed: 0" /tmp/tidedb-e2e-del.log || fail "writes failed while a pod was deleted"
# The old pod may still be stopping, or already gone before the StatefulSet has created the
# new one (then "kubectl wait" fails at once with NotFound): wait for a pod with a new UID.
for _ in $(seq 1 90); do
  uid=$(k get pod "$RELEASE-1" -o jsonpath='{.metadata.uid}' 2>/dev/null || true)
  [[ -n $uid && $uid != "$old_uid" ]] && break
  sleep 2
done
[[ -n $uid && $uid != "$old_uid" ]] || fail "the StatefulSet did not recreate $RELEASE-1"
k wait --for=condition=Ready "pod/$RELEASE-1" --timeout 180s >/dev/null
wait_members up 3 60
for _ in $(seq 1 60); do [[ $(scrape_all tidedb_hints_pending) == 0 ]] && break; sleep 2; done
echo "hints delivered to the recreated pod: $(scrape_all tidedb_hints_delivered_total), still pending: $(scrape_all tidedb_hints_pending)"
[[ $(scrape_all tidedb_hints_pending) == 0 ]] || fail "hints were not delivered"
missing=$(k exec tidedb-client -- sh -c 'm=0; for i in $(seq 1 300); do [ "$(tidedb --node '"$NODE"' get del-$i --consistency quorum 2>/dev/null)" = "v$i" ] || m=$((m+1)); done; echo $m')
[[ $missing == 0 ]] || fail "$missing writes missing after the pod came back"
echo "all 300 writes readable at quorum"

step "rolling restart under load"
k exec tidedb-client -- sh -c 'rm -f /tmp/stop /tmp/acked; i=0; failed=0
  while [ ! -f /tmp/stop ]; do i=$((i+1))
    if tidedb --node '"$NODE"' put roll-$i v$i --consistency quorum 2>/dev/null; then echo roll-$i >> /tmp/acked; else failed=$((failed+1)); fi
  done; echo "writes attempted: $i, failed: $failed" > /tmp/writer.log' &
WRITER=$!
k exec tidedb-client -- tidedb --node "$NODE" bench --ops 1000000 --concurrency 4 --write-ratio 0.2 --keys 2000 >/tmp/tidedb-e2e-bench.log 2>&1 &
BENCH=$!
sleep 3
k rollout restart "statefulset/$RELEASE"
k rollout status "statefulset/$RELEASE" --timeout 10m
k exec tidedb-client -- touch /tmp/stop
wait $WRITER || true
kill $BENCH 2>/dev/null || true; wait $BENCH 2>/dev/null || true
k exec tidedb-client -- cat /tmp/writer.log
acked=$(k exec tidedb-client -- sh -c 'wc -l < /tmp/acked')
missing=$(k exec tidedb-client -- sh -c 'm=0; while read key; do [ "$(tidedb --node '"$NODE"' get $key --consistency quorum 2>/dev/null)" = "v${key#roll-}" ] || m=$((m+1)); done < /tmp/acked; echo $m')
echo "acknowledged writes during the rollout: $acked, missing afterwards: $missing"
[[ $missing == 0 ]] || fail "$missing acknowledged writes lost during the rolling restart"
wait_members up 3 60

step "scale out to 4"
helm upgrade "$RELEASE" deploy/helm/tidedb -n "$NS" --reuse-values --set replicaCount=4 --wait --timeout 5m >/dev/null
wait_members up 4 120
$OPERATOR && wait_cluster "Stable 4" 120
cli cluster status

if $OPERATOR; then
  step "scale in to 3 with helm upgrade alone (the operator decommissions first), while writing"
  k exec tidedb-client -- sh -c 'rm -f /tmp/stop /tmp/acked; i=0; failed=0
    while [ ! -f /tmp/stop ]; do i=$((i+1))
      if tidedb --node '"$NODE"' put scalein-$i v$i --consistency quorum 2>/dev/null; then echo scalein-$i >> /tmp/acked; else failed=$((failed+1)); fi
      sleep 0.02
    done; echo "writes attempted: $i, failed: $failed" > /tmp/writer.log' &
  WRITER=$!
  sleep 2
  started=$(date +%s)
  helm upgrade "$RELEASE" deploy/helm/tidedb -n "$NS" --reuse-values --set replicaCount=3 --wait --timeout 5m >/dev/null
  # Helm applied the live replica count, so it did not remove the pod itself.
  manifest=$(helm get manifest "$RELEASE" -n "$NS")
  applied() { awk -v k="kind: $1" 'BEGIN { RS = "\n---\n" } index("\n" $0 "\n", "\n" k "\n")' <<<"$manifest" | grep -m1 '^  replicas:'; }
  [[ $(applied StatefulSet) == "  replicas: 4" && $(applied TideDBCluster) == "  replicas: 3" ]] ||
    fail "helm applied StatefulSet '$(applied StatefulSet)' and TideDBCluster '$(applied TideDBCluster)'"
  echo "helm applied: StatefulSet replicas 4 (the live count), TideDBCluster replicas 3"
  wait_cluster "Stable 3" 300
  echo "scaled in by the operator in $(($(date +%s) - started)) s"
  k exec tidedb-client -- touch /tmp/stop
  wait $WRITER || true
  k exec tidedb-client -- cat /tmp/writer.log
  k exec tidedb-client -- cat /tmp/writer.log | grep -q "failed: 0$" || fail "writes failed during the scale-in"
  missing=$(k exec tidedb-client -- sh -c 'm=0; while read key; do [ "$(tidedb --node '"$NODE"' get $key --consistency quorum 2>/dev/null)" = "v${key#scalein-}" ] || m=$((m+1)); done < /tmp/acked; echo $m')
  echo "acknowledged writes during the scale-in: $(k exec tidedb-client -- sh -c 'wc -l < /tmp/acked'), missing afterwards: $missing"
  [[ $missing == 0 ]] || fail "$missing acknowledged writes lost during the scale-in"
  k wait --for=delete "pvc/data-$RELEASE-3" --timeout 120s >/dev/null 2>&1 || true
  if k get pvc "data-$RELEASE-3" >/dev/null 2>&1; then fail "the volume claim of $RELEASE-3 was not deleted"; fi
  echo "volume claim data-$RELEASE-3 deleted; claims left: $(k get pvc -o name | tr '\n' ' ')"
  events=$(k get events --field-selector "involvedObject.kind=TideDBCluster,involvedObject.name=$RELEASE" \
    --sort-by .metadata.creationTimestamp -o custom-columns=REASON:.reason,MESSAGE:.message --no-headers)
  echo "$events"
  for reason in Decommissioning PodRemoved VolumeClaimDeleted Decommissioned; do
    grep -q "^$reason " <<<"$events" || fail "no $reason event on the TideDBCluster"
  done
  k get tidedbcluster "$RELEASE"
  # The operator kept passing its probes through the scale-out and the scale-in.
  op_pod=$(k get pod -l "app.kubernetes.io/name=tidedb-operator,app.kubernetes.io/instance=$RELEASE" \
    -o jsonpath='{.items[0].metadata.name}')
  op_state=$(k get pod "$op_pod" -o jsonpath='{.spec.containers[0].livenessProbe.httpGet.path} {.spec.containers[0].readinessProbe.httpGet.path} {.status.containerStatuses[0].ready} {.status.containerStatuses[0].restartCount}')
  [[ $op_state == "/health/live /health/ready true 0" ]] ||
    fail "operator pod $op_pod: expected both probes, ready and no restart, got '$op_state'"
  echo "operator pod $op_pod: liveness /health/live, readiness /health/ready, ready, 0 restarts"
else
  step "scale in to 3 (decommission first)"
  scripts/k8s-scale-down.sh "$RELEASE" 3 -n "$NS"
  helm upgrade "$RELEASE" deploy/helm/tidedb -n "$NS" --reuse-values --set replicaCount=3 --wait --timeout 5m >/dev/null
fi
wait_members up 3 60
[[ $(members left) == 1 ]] || fail "the removed node should be listed as left"
cli cluster status
missing=$(k exec tidedb-client -- sh -c 'm=0; for i in $(seq 1 300); do [ "$(tidedb --node '"$NODE"' get del-$i --consistency quorum 2>/dev/null)" = "v$i" ] || m=$((m+1)); done; echo $m')
[[ $missing == 0 ]] || fail "$missing keys missing after scaling in"
echo "all data readable after scaling in"

step "metrics"
up=$(scrape_all 'tidedb_cluster_members{status="up"}')
[[ $up == 9 ]] || fail "expected 3 nodes x 3 up members in metrics, got $up"
echo "tidedb_cluster_members{status=\"up\"} summed over pods: $up; requests served: $(scrape_all 'tidedb_requests_total{op="put",status="ok"}') puts"
if $TLS; then
  peer_failures=$(scrape_all 'tidedb_tls_handshake_failures_total{api="peer"}')
  scrape0=$(scrape "$RELEASE-0")
  grep -qF 'tidedb_tls_handshake_failures_total{api="peer"}' <<<"$scrape0" ||
    fail "tidedb_tls_handshake_failures_total is not exported"
  echo "failed peer TLS handshakes summed over pods: $peer_failures"
  [[ $(k get secret "$RELEASE-tls" -o jsonpath='{.data}' | sha256sum) == "$SECRET_SUM" ]] || fail "the generated TLS Secret changed during the upgrades"
  echo "generated TLS Secret unchanged by the upgrades"
fi

if $AUTH; then
  [[ $(scrape_all tidedb_auth_token_file_valid) == 3 ]] || fail "a node is not using the latest token file"
  echo "tidedb_auth_token_file_valid summed over pods: 3"
  [[ $(k exec tidedb-client -- tidedb --node "$NODE" --token-file /tmp/reader.token get e2e:hello) == world ]] ||
    fail "the token added to the Secret was lost in the upgrades"
  [[ $(k get secret "$RELEASE-auth" -o jsonpath='{.data}' | sha256sum) == "$AUTH_SUM" ]] || fail "the generated token Secret changed during the upgrades"
  echo "generated token Secret (with the added token) unchanged by the upgrades"
fi

step "PASSED"
if ! $KEEP && ! $REUSE; then kind delete cluster --name "$CLUSTER"; fi
