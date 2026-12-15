#!/usr/bin/env bash
# Checks that every metric used by the Grafana dashboard and the Prometheus alert rules is
# exported by a TideDB node. Pass a saved scrape, or let the script start a temporary node.
#
#   scripts/check-monitoring.sh                 # starts the release tidedb-server briefly
#   scripts/check-monitoring.sh metrics.txt     # uses a saved /metrics output
#   TIDEDB_SERVER=path/to/tidedb-server scripts/check-monitoring.sh   # another build, e.g. debug
set -euo pipefail
cd "$(dirname "$0")/.."
SCRAPE=${1:-}
if [[ -z $SCRAPE ]]; then
  SERVER=${TIDEDB_SERVER:-${CARGO_TARGET_DIR:-target}/release/tidedb-server}
  if [[ -z ${TIDEDB_SERVER:-} && ! -x $SERVER ]]; then cargo build --release --quiet -p tidedb-node; fi
  dir=$(mktemp -d)
  "$SERVER" --data-dir "$dir" --listen 127.0.0.1:7179 --peer-listen 127.0.0.1:7178 \
    --unsafe-no-fsync >"$dir/log" 2>&1 &
  pid=$!
  # Wait for the node to finish its graceful shutdown before deleting its data directory.
  trap 'kill $pid 2>/dev/null; wait $pid 2>/dev/null; rm -rf "$dir"' EXIT
  for _ in $(seq 1 50); do curl -sf 127.0.0.1:7179/health/ready >/dev/null && break; sleep 0.1; done
  curl -sf -X PUT --data v 127.0.0.1:7179/v1/kv/k >/dev/null
  SCRAPE="$dir/metrics.txt"
  curl -sf 127.0.0.1:7179/metrics >"$SCRAPE"
fi
python3 - "$SCRAPE" <<'PY'
import json, re, sys
exported = {l.split()[2] for l in open(sys.argv[1]) if l.startswith("# TYPE ")}
def used(text):
    names = set(re.findall(r"\b(tidedb_[a-z_]+)", text))
    out = set()
    for n in names:
        base = re.sub(r"_(bucket|sum|count)$", "", n)
        out.add(base if base in exported else n)
    return out
dash = json.load(open("deploy/grafana/dashboards/tidedb.json"))
exprs = " ".join(t["expr"] for p in dash["panels"] for t in p.get("targets", []))
problems = []
for source, names in [("dashboard", used(exprs)), ("alerts", used(open("deploy/prometheus/alerts.yml").read()))]:
    missing = sorted(names - exported)
    print(f"{source}: {len(names)} metrics used, {len(missing)} not exported {missing if missing else ''}")
    problems += missing
sys.exit(1 if problems else 0)
PY
# The Helm chart ships copies of the alert rules and the dashboard; they must stay identical.
cmp -s deploy/prometheus/alerts.yml deploy/helm/tidedb/files/alerts.yml || { echo "chart copy of alerts.yml differs"; exit 1; }
cmp -s deploy/grafana/dashboards/tidedb.json deploy/helm/tidedb/files/tidedb-dashboard.json || { echo "chart copy of the dashboard differs"; exit 1; }
echo "chart copies of alerts and dashboard are up to date"
