#!/usr/bin/env bash
# Checks that every metric used by the Grafana dashboard and the Prometheus alert rules is
# exported by a TideKV node. Pass a saved scrape, or let the script start a temporary node.
#
#   scripts/check-monitoring.sh                 # starts target/release/tidekv-server briefly
#   scripts/check-monitoring.sh metrics.txt     # uses a saved /metrics output
set -euo pipefail
cd "$(dirname "$0")/.."
SCRAPE=${1:-}
if [[ -z $SCRAPE ]]; then
  [[ -x target/release/tidekv-server ]] || cargo build --release --quiet -p tidekv-node
  dir=$(mktemp -d)
  target/release/tidekv-server --data-dir "$dir" --listen 127.0.0.1:7179 --peer-listen 127.0.0.1:7178 \
    --unsafe-no-fsync >"$dir/log" 2>&1 &
  pid=$!
  trap 'kill $pid 2>/dev/null; rm -rf "$dir"' EXIT
  for _ in $(seq 1 50); do curl -sf 127.0.0.1:7179/health/ready >/dev/null && break; sleep 0.1; done
  curl -sf -X PUT --data v 127.0.0.1:7179/v1/kv/k >/dev/null
  SCRAPE="$dir/metrics.txt"
  curl -sf 127.0.0.1:7179/metrics >"$SCRAPE"
fi
python3 - "$SCRAPE" <<'PY'
import json, re, sys
exported = {l.split()[2] for l in open(sys.argv[1]) if l.startswith("# TYPE ")}
def used(text):
    names = set(re.findall(r"\b(tidekv_[a-z_]+)", text))
    out = set()
    for n in names:
        base = re.sub(r"_(bucket|sum|count)$", "", n)
        out.add(base if base in exported else n)
    return out
dash = json.load(open("deploy/grafana/dashboards/tidekv.json"))
exprs = " ".join(t["expr"] for p in dash["panels"] for t in p.get("targets", []))
problems = []
for source, names in [("dashboard", used(exprs)), ("alerts", used(open("deploy/prometheus/alerts.yml").read()))]:
    missing = sorted(names - exported)
    print(f"{source}: {len(names)} metrics used, {len(missing)} not exported {missing if missing else ''}")
    problems += missing
sys.exit(1 if problems else 0)
PY
# The Helm chart ships copies of the alert rules and the dashboard; they must stay identical.
cmp -s deploy/prometheus/alerts.yml deploy/helm/tidekv/files/alerts.yml || { echo "chart copy of alerts.yml differs"; exit 1; }
cmp -s deploy/grafana/dashboards/tidekv.json deploy/helm/tidekv/files/tidekv-dashboard.json || { echo "chart copy of the dashboard differs"; exit 1; }
echo "chart copies of alerts and dashboard are up to date"
