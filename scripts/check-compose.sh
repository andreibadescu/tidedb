#!/usr/bin/env bash
# Brings up the docker compose stack, checks it, runs the failure demo and tears it down.
#
#   scripts/check-compose.sh [--keep]
set -euo pipefail
cd "$(dirname "$0")/../deploy/compose"
KEEP=${1:-}
CLI=../../target/release/tidedb
[[ -x $CLI ]] || (cd ../.. && cargo build --release --quiet -p tidedb-cli)
fail() { echo "FAIL: $*" >&2; docker compose ps >&2; exit 1; }
prom() { curl -s "127.0.0.1:9090/api/v1/$1"; }
json() { python3 -c "import json,sys; d=json.load(sys.stdin); print($1)"; }
[[ $KEEP == --keep ]] || trap 'docker compose down -v >/dev/null 2>&1' EXIT

echo "==> docker compose up"
docker compose up -d --build --wait >/dev/null 2>&1 || fail "stack did not become healthy"
up=$($CLI cluster status --json | json 'sum(m["status"]=="up" for m in d["members"])')
[[ $up == 3 ]] || fail "expected 3 members up, got $up"
echo "    3 TideDB nodes up"
for _ in $(seq 1 30); do
  targets=$(prom targets | json 'sum(t["health"]=="up" for t in d["data"]["activeTargets"])')
  [[ $targets == 3 ]] && break; sleep 1
done
[[ $targets == 3 ]] || fail "expected 3 Prometheus targets up, got $targets"
rules=$(prom rules | json 'sum(len(g["rules"]) for g in d["data"]["groups"])')
[[ $rules -ge 7 ]] || fail "expected the alert rules to be loaded, got $rules"
dash=$(curl -s 127.0.0.1:3000/api/dashboards/uid/tidedb | json 'len(d["dashboard"]["panels"])')
echo "    Prometheus: 3 targets up, $rules rules; Grafana: TideDB dashboard with $dash panels"

echo "==> failure demo: stop tidedb-2"
docker compose stop tidedb-2 >/dev/null 2>&1
$CLI put compose-check "written while tidedb-2 is down" --consistency quorum >/dev/null 2>&1 || fail "quorum write failed with one node down"
echo "    quorum write ok"
for _ in $(seq 1 40); do
  firing=$(prom alerts | json '",".join(a["labels"]["alertname"] for a in d["data"]["alerts"] if a["state"]=="firing")')
  [[ $firing == *TideDBNodeDown* ]] && break; sleep 5
done
[[ $firing == *TideDBNodeDown* ]] || fail "TideDBNodeDown did not fire"
echo "    TideDBNodeDown firing"
docker compose start tidedb-2 >/dev/null 2>&1
for _ in $(seq 1 30); do $CLI --node 127.0.0.1:7080 health >/dev/null 2>&1 && break; sleep 1; done
[[ $($CLI --node 127.0.0.1:7080 get compose-check --consistency all) == "written while tidedb-2 is down" ]] || fail "read after recovery"
echo "    tidedb-2 back; value readable at all"
echo "all compose checks passed"
