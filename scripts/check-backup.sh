#!/usr/bin/env bash
# Backs up a 3-node cluster to a real S3-compatible server and restores it into a new 4-node
# cluster, all from the image:
#
#   TIDEDB_IMAGE=tidedb:e2e scripts/check-backup.sh [--keep]
#
# Locally it runs in the test VM (scripts/vm-check backup). It needs Docker and pulls the
# S3-compatible server (VersityGW, which checks every request's AWS Signature Version 4).
set -euo pipefail
IMAGE=${TIDEDB_IMAGE:-tidedb:local}
S3_IMAGE=versity/versitygw:v1.12.0@sha256:6c597c8e9f7aa4ea25ebc1c414349949d1b385a08eac84705e1ec2a876bb8158
KEEP=${1:-}
NET=tidedb-backup
# Test credentials for the throwaway server only.
KEY=tidedb-check
SECRET=tidedb-check-secret-0123456789
SRC=(tb-src-1 tb-src-2 tb-src-3)
DST=(tb-dst-1 tb-dst-2 tb-dst-3 tb-dst-4)

fail() { echo "FAIL: $*" >&2; docker ps -a --filter "network=$NET" >&2 || true; exit 1; }
cleanup() {
  docker rm -f -v tb-s3 "${SRC[@]}" "${DST[@]}" >/dev/null 2>&1 || true
  docker network rm "$NET" >/dev/null 2>&1 || true
}
[[ $KEEP == --keep ]] || trap cleanup EXIT
cleanup

node() { # name seed
  docker run -d --name "$1" --network "$NET" --read-only \
    -e TIDEDB_ADVERTISE="$1:7071" -e TIDEDB_ADVERTISE_CLIENT="$1:7070" -e TIDEDB_SEEDS="$2:7071" \
    "$IMAGE" >/dev/null
}
cli() { local c=$1; shift; docker exec "$c" tidedb "$@"; }
job() { # node command...: the CLI in a container of its own, as a backup job would run it
  local c=$1; shift
  docker run --rm --network "$NET" --read-only --tmpfs /tmp -e AWS_ACCESS_KEY_ID="$KEY" \
    -e AWS_SECRET_ACCESS_KEY="$SECRET" -e TIDEDB_S3_ENDPOINT=http://tb-s3:7070 \
    -e TIDEDB_NODE="$c:7070" --entrypoint tidedb "$IMAGE" "$@"
}
wait_up() { # container count
  for _ in $(seq 1 60); do
    up=$(cli "$1" cluster status --json 2>/dev/null | grep -o '"status":"up"' | wc -l || true)
    [[ $up -eq $2 ]] && return 0
    sleep 1
  done
  fail "$1 does not see $2 members up"
}

echo "==> S3-compatible server and a 3-node cluster"
docker network create "$NET" >/dev/null
# The posix backend stores each bucket as a directory; create the bucket before serving.
docker run -d --name tb-s3 --network "$NET" --entrypoint sh "$S3_IMAGE" \
  -c "mkdir -p /data/backups && exec versitygw --access $KEY --secret $SECRET --port :7070 posix /data" >/dev/null
for c in "${SRC[@]}"; do node "$c" "${SRC[0]}"; done
wait_up "${SRC[0]}" 3

echo "==> data: a benchmark's keys, plus named values and deletes"
cli "${SRC[0]}" bench --ops 3000 --concurrency 8 --write-ratio 1.0 --keys 2000 \
  --nodes "${SRC[0]}:7070,${SRC[1]}:7070,${SRC[2]}:7070" >/dev/null
for i in $(seq 1 20); do cli "${SRC[$((i % 3))]}" put "named:$i" "value $i" >/dev/null 2>&1; done
for i in $(seq 1 5); do cli "${SRC[0]}" delete "named:$i" >/dev/null 2>&1; done

echo "==> tidedb cluster snapshot --to s3://backups/tidedb"
out=$(job "${SRC[1]}" cluster snapshot --to s3://backups/tidedb --name check 2>&1) ||
  fail "snapshot: $out"
echo "    ${out##*$'\n'}"
[[ $out == *"backup check: 3 nodes"* ]] || fail "unexpected output: $out"
for c in "${SRC[@]}"; do
  [[ -z $(docker exec "$c" ls /var/lib/tidedb/snapshots 2>/dev/null) ]] ||
    fail "$c kept its snapshot"
done
docker rm -f -v "${SRC[@]}" >/dev/null

echo "==> a new 4-node cluster: tidedb restore --from s3://backups/tidedb/check"
for c in "${DST[@]}"; do node "$c" "${DST[0]}"; done
wait_up "${DST[0]}" 4
out=$(job "${DST[2]}" restore --from s3://backups/tidedb/check 2>&1) || fail "restore: $out"
printf '%s\n' "$out" | while IFS= read -r line; do echo "    $line"; done
[[ $out == *"every key matches the backup"* ]] || fail "restore did not verify every key"
for i in 6 13 20; do
  [[ $(cli "${DST[3]}" get "named:$i" --consistency one) == "value $i" ]] || fail "named:$i on ${DST[3]}"
done
code=0; cli "${DST[0]}" get named:3 >/dev/null 2>&1 || code=$?
[[ $code == 2 ]] || fail "named:3 was deleted before the backup, got exit code $code"
echo "    named values read back from every node, deleted keys stay deleted"
echo "backup check passed"
