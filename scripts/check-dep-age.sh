#!/usr/bin/env bash
# Checks every crates.io package in Cargo.lock against the supply-chain rule:
# a version must have been published at least MIN_AGE_DAYS (default 7) days before CUTOFF.
#
#   scripts/check-dep-age.sh                     # cutoff = now
#   CUTOFF=2026-12-14 scripts/check-dep-age.sh   # cutoff = the day the lockfile was last updated
#
# Results are cached in $CARGO_TARGET_DIR (default target/)/dep-age-cache.json, because publish dates never change.
# The script exits 1 and lists the offenders if any package is too new.
# Fix an offender with: cargo update -p <name> --precise <older-version>
set -euo pipefail
cd "$(dirname "$0")/.."
exec python3 - "$@" <<'PY'
import datetime, json, os, sys, time, tomllib, urllib.request

min_age = int(os.environ.get("MIN_AGE_DAYS", "7"))
cutoff_env = os.environ.get("CUTOFF")
cutoff = (datetime.datetime.fromisoformat(cutoff_env).replace(tzinfo=datetime.timezone.utc)
          if cutoff_env else datetime.datetime.now(datetime.timezone.utc))
limit = cutoff - datetime.timedelta(days=min_age)

with open("Cargo.lock", "rb") as f:
    lock = tomllib.load(f)
pkgs = sorted({(p["name"], p["version"]) for p in lock["package"]
               if p.get("source", "").startswith("registry+")})

cache_dir = os.environ.get("CARGO_TARGET_DIR") or "target"
cache_path = os.path.join(cache_dir, "dep-age-cache.json")
os.makedirs(cache_dir, exist_ok=True)
cache = json.load(open(cache_path)) if os.path.exists(cache_path) else {}

too_new = []
for name, ver in pkgs:
    key = f"{name}@{ver}"
    if key not in cache:
        req = urllib.request.Request(f"https://crates.io/api/v1/crates/{name}/{ver}",
                                     headers={"User-Agent": "tidedb-dep-age-check"})
        with urllib.request.urlopen(req, timeout=30) as r:
            cache[key] = json.load(r)["version"]["created_at"]
        json.dump(cache, open(cache_path, "w"), indent=0, sort_keys=True)
        time.sleep(1)  # crates.io crawler policy: at most one request per second
    published = datetime.datetime.fromisoformat(cache[key])
    if published > limit:
        too_new.append((key, cache[key][:10]))

print(f"checked {len(pkgs)} crates; rule: published before {limit.date()} "
      f"({min_age} days before {cutoff.date()})")
for key, date in too_new:
    print(f"  TOO NEW: {key} (published {date})")
sys.exit(1 if too_new else 0)
PY
