#!/usr/bin/env bash
# Safely scales a TideDB StatefulSet down.
#
#   scripts/k8s-scale-down.sh <statefulset> <replicas> [-n <namespace>]
#
# Plain `kubectl scale` would just delete the highest pods, which TideDB sees as node failures:
# their data would be one copy short until someone removed them. This script instead, for each
# pod above the target, from the highest down:
#   1. runs `tidedb cluster decommission` in the pod (it hands its data to the new owners),
#   2. waits until pod 0 sees the node as `left`,
# then scales the StatefulSet and deletes the volumes of the removed pods, so a later scale-up
# starts those pods as brand-new nodes.
set -euo pipefail
[[ $# -ge 2 ]] || { sed -n '2,13p' "$0" | sed 's/^# \{0,1\}//'; exit 2; }
sts=$1 target=$2; shift 2
k() { kubectl "$@"; }
ns_args=("$@")
current=$(k "${ns_args[@]}" get statefulset "$sts" -o jsonpath='{.spec.replicas}')
rf=$(k "${ns_args[@]}" get statefulset "$sts" -o jsonpath='{.spec.template.spec.containers[0].env[?(@.name=="TIDEDB_REPLICATION_FACTOR")].value}')
(( target < current )) || { echo "$sts already has $current replicas (target $target)"; exit 0; }
(( target >= 1 )) || { echo "cannot scale below 1 replica" >&2; exit 2; }
if (( target < ${rf:-1} )); then
  echo "WARNING: $target replicas is below the replication factor ($rf); every node will hold every key." >&2
fi

status_of() { # status of the member whose client address starts with "<pod>.", as seen by pod 0
  k "${ns_args[@]}" exec "$sts-0" -c tidedb -- tidedb cluster status --json |
    python3 -c 'import json,sys; m=[x["status"] for x in json.load(sys.stdin)["members"] if x["address"].startswith(sys.argv[1]+".")]; print(m[0] if m else "unknown")' "$1"
}

for ((i = current - 1; i >= target; i--)); do
  pod="$sts-$i"
  echo "==> decommissioning $pod"
  k "${ns_args[@]}" exec "$pod" -c tidedb -- tidedb --timeout-ms 600000 cluster decommission
  for _ in $(seq 1 60); do
    [[ $(status_of "$pod") == left ]] && break
    sleep 2
  done
  [[ $(status_of "$pod") == left ]] || { echo "$pod is not seen as left; stopping" >&2; exit 1; }
  echo "    $pod has left the cluster"
done

echo "==> scaling $sts from $current to $target replicas"
k "${ns_args[@]}" scale statefulset "$sts" --replicas="$target"
for ((i = current - 1; i >= target; i--)); do
  k "${ns_args[@]}" wait --for=delete "pod/$sts-$i" --timeout=120s 2>/dev/null || true
  k "${ns_args[@]}" delete pvc "data-$sts-$i" --ignore-not-found --wait=false
done
echo "done. If the release is managed by Helm, keep it in sync with: helm upgrade <release> <chart> --reuse-values --set replicaCount=$target"
