#!/usr/bin/env bash
# End-to-end test of the TideDB Helm chart on a local kind cluster.
#
#   scripts/k8s-e2e.sh [--reuse-cluster] [--keep] [--skip-build]
#
#   --reuse-cluster  use the current kubectl context instead of creating a kind cluster (CI)
#   --keep           leave the cluster running afterwards
#   --skip-build     use an existing tidedb:e2e image
#
# Steps: build the image, load it into kind, install the chart, run `helm test`, then check
# reads and writes through the Service, recovery from a deleted pod, a rolling restart under
# load, scaling out to 4 and back in to 3, and the metrics endpoint.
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
REUSE=false KEEP=false BUILD=true
for arg in "$@"; do
  case $arg in
    --reuse-cluster) REUSE=true ;;
    --keep) KEEP=true ;;
    --skip-build) BUILD=false ;;
    *) sed -n '2,13p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
  esac
done

STARTED=$(date +%s)
step() { printf '\n==> [%3ss] %s\n' "$(($(date +%s) - STARTED))" "$*"; }
fail() { echo "FAIL: $*" >&2; k get pods -o wide >&2 || true; exit 1; }
k() { kubectl -n "$NS" "$@"; }
cli() { k exec tidedb-client -- tidedb --node "$RELEASE:7070" "$@"; }
members() { # number of members with the given status, as seen through the Service
  cli cluster status --json | python3 -c 'import json,sys; print(sum(m["status"]==sys.argv[1] for m in json.load(sys.stdin)["members"]))' "$1"
}
wait_members() { # status count timeout_s
  for _ in $(seq 1 "$3"); do [[ $(members "$1" 2>/dev/null) == "$2" ]] && return 0; sleep 1; done
  fail "expected $2 members '$1', got $(members "$1")"
}
scrape_all() { # sum of a metric over all ready pods
  local total=0 v
  for pod in $(k get pods -l app.kubernetes.io/name=tidedb -o jsonpath='{.items[*].metadata.name}'); do
    v=$(k exec "$pod" -c tidedb -- bash -c 'exec 3<>/dev/tcp/127.0.0.1/7070; printf "GET /metrics HTTP/1.0\r\n\r\n" >&3; cat <&3' 2>/dev/null |
      awk -v m="$1" '$1==m {print $2}')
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

step "install the chart (3 replicas, NetworkPolicy on)"
kubectl create namespace "$NS" --dry-run=client -o yaml | kubectl apply -f - >/dev/null
helm upgrade --install "$RELEASE" deploy/helm/tidedb -n "$NS" --wait --timeout 5m \
  --set image.repository=tidedb --set image.tag=e2e --set image.pullPolicy=Never \
  --set networkPolicy.enabled=true --set resources.requests.cpu=50m
k get pods -o wide

step "helm test"
helm test "$RELEASE" -n "$NS" --logs | tail -12

step "client pod"
k delete pod tidedb-client --ignore-not-found --wait >/dev/null
k run tidedb-client --image "$IMAGE" --image-pull-policy Never --restart Never --command -- sleep 7200 >/dev/null
k wait --for=condition=Ready pod/tidedb-client --timeout 120s >/dev/null
wait_members up 3 30
cli cluster status
cli put e2e:hello world --consistency all >/dev/null 2>&1
[[ $(cli get e2e:hello --consistency all) == world ]] || fail "put/get through the Service"
echo "put/get through the Service: ok"

step "delete a pod while writing at quorum"
k exec tidedb-client -- sh -c '
  ok=0; failed=0
  for i in $(seq 1 300); do
    if tidedb --node '"$RELEASE"':7070 put del-$i v$i --consistency quorum 2>/dev/null; then ok=$((ok+1)); else failed=$((failed+1)); fi
    sleep 0.02
  done
  echo "writes acknowledged: $ok, failed: $failed"' >/tmp/tidedb-e2e-del.log 2>&1 &
WRITER=$!
sleep 1
k delete pod "$RELEASE-1" --wait=false
wait $WRITER
cat /tmp/tidedb-e2e-del.log
grep -q "failed: 0" /tmp/tidedb-e2e-del.log || fail "writes failed while a pod was deleted"
k wait --for=condition=Ready "pod/$RELEASE-1" --timeout 180s >/dev/null
wait_members up 3 60
for _ in $(seq 1 60); do [[ $(scrape_all tidedb_hints_pending) == 0 ]] && break; sleep 2; done
echo "hints delivered to the recreated pod: $(scrape_all tidedb_hints_delivered_total), still pending: $(scrape_all tidedb_hints_pending)"
[[ $(scrape_all tidedb_hints_pending) == 0 ]] || fail "hints were not delivered"
missing=$(k exec tidedb-client -- sh -c 'm=0; for i in $(seq 1 300); do [ "$(tidedb --node '"$RELEASE"':7070 get del-$i --consistency quorum 2>/dev/null)" = "v$i" ] || m=$((m+1)); done; echo $m')
[[ $missing == 0 ]] || fail "$missing writes missing after the pod came back"
echo "all 300 writes readable at quorum"

step "rolling restart under load"
k exec tidedb-client -- sh -c 'rm -f /tmp/stop /tmp/acked; i=0; failed=0
  while [ ! -f /tmp/stop ]; do i=$((i+1))
    if tidedb --node '"$RELEASE"':7070 put roll-$i v$i --consistency quorum 2>/dev/null; then echo roll-$i >> /tmp/acked; else failed=$((failed+1)); fi
  done; echo "writes attempted: $i, failed: $failed" > /tmp/writer.log' &
WRITER=$!
k exec tidedb-client -- tidedb --node "$RELEASE:7070" bench --ops 1000000 --concurrency 4 --write-ratio 0.2 --keys 2000 >/tmp/tidedb-e2e-bench.log 2>&1 &
BENCH=$!
sleep 3
k rollout restart "statefulset/$RELEASE"
k rollout status "statefulset/$RELEASE" --timeout 10m
k exec tidedb-client -- touch /tmp/stop
wait $WRITER || true
kill $BENCH 2>/dev/null || true; wait $BENCH 2>/dev/null || true
k exec tidedb-client -- cat /tmp/writer.log
acked=$(k exec tidedb-client -- sh -c 'wc -l < /tmp/acked')
missing=$(k exec tidedb-client -- sh -c 'm=0; while read key; do [ "$(tidedb --node '"$RELEASE"':7070 get $key --consistency quorum 2>/dev/null)" = "v${key#roll-}" ] || m=$((m+1)); done < /tmp/acked; echo $m')
echo "acknowledged writes during the rollout: $acked, missing afterwards: $missing"
[[ $missing == 0 ]] || fail "$missing acknowledged writes lost during the rolling restart"
wait_members up 3 60

step "scale out to 4"
helm upgrade "$RELEASE" deploy/helm/tidedb -n "$NS" --reuse-values --set replicaCount=4 --wait --timeout 5m >/dev/null
wait_members up 4 60
cli cluster status

step "scale in to 3 (decommission first)"
scripts/k8s-scale-down.sh "$RELEASE" 3 -n "$NS"
helm upgrade "$RELEASE" deploy/helm/tidedb -n "$NS" --reuse-values --set replicaCount=3 --wait --timeout 5m >/dev/null
wait_members up 3 60
[[ $(members left) == 1 ]] || fail "the removed node should be listed as left"
cli cluster status
missing=$(k exec tidedb-client -- sh -c 'm=0; for i in $(seq 1 300); do [ "$(tidedb --node '"$RELEASE"':7070 get del-$i --consistency quorum 2>/dev/null)" = "v$i" ] || m=$((m+1)); done; echo $m')
[[ $missing == 0 ]] || fail "$missing keys missing after scaling in"
echo "all data readable after scaling in"

step "metrics"
up=$(scrape_all 'tidedb_cluster_members{status="up"}')
[[ $up == 9 ]] || fail "expected 3 nodes x 3 up members in metrics, got $up"
echo "tidedb_cluster_members{status=\"up\"} summed over pods: $up; requests served: $(scrape_all 'tidedb_requests_total{op="put",status="ok"}') puts"

step "PASSED"
if ! $KEEP && ! $REUSE; then kind delete cluster --name "$CLUSTER"; fi
