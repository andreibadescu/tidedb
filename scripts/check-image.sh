#!/usr/bin/env bash
# Checks the behaviour of a TideDB container image.
#
#   scripts/check-image.sh [image]        # default: tidedb:local
#
# 1. refuses to start without TIDEDB_ADVERTISE, with a helpful message
# 2. runs as UID 10001 with a read-only root filesystem and becomes healthy
# 3. `docker stop` exits 0, and data survives into a new container on the same volume
# 4. is smaller than 150 MB unpacked
set -euo pipefail
IMAGE=${1:-tidedb:local}
NAME=tidedb-check-$$
VOL=tidedb-check-$$
PORT=${CHECK_PORT:-7370}
cleanup() { docker rm -f "$NAME" "$NAME-2" >/dev/null 2>&1 || true; docker volume rm -f "$VOL" >/dev/null 2>&1 || true; }
trap cleanup EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
cli() { docker run --rm --network "container:$1" --entrypoint tidedb "$IMAGE" --node 127.0.0.1:7070 "${@:2}"; }

echo "==> 1. refuses to start without TIDEDB_ADVERTISE"
out=$(docker run --rm "$IMAGE" 2>&1) && fail "container started without TIDEDB_ADVERTISE"
grep -q -- "--advertise" <<<"$out" || fail "error does not mention --advertise: $out"
echo "    ok: $(tail -1 <<<"$out")"

echo "==> 2. non-root, read-only root filesystem, healthy"
docker run -d --name "$NAME" --read-only --cap-drop ALL --security-opt no-new-privileges \
  -e TIDEDB_ADVERTISE="$NAME:7071" -v "$VOL:/var/lib/tidedb" "$IMAGE" >/dev/null
for _ in $(seq 1 60); do
  [[ $(docker inspect -f '{{.State.Health.Status}}' "$NAME") == healthy ]] && break
  sleep 1
done
[[ $(docker inspect -f '{{.State.Health.Status}}' "$NAME") == healthy ]] || fail "container did not become healthy"
uid=$(docker exec "$NAME" id -u)
[[ $uid == 10001 ]] || fail "runs as UID $uid"
echo "    ok: healthy, uid $uid"

echo "==> 3. graceful stop keeps data"
cli "$NAME" put image-check "survives restarts" >/dev/null 2>&1
docker stop "$NAME" >/dev/null
code=$(docker inspect -f '{{.State.ExitCode}}' "$NAME")
[[ $code == 0 ]] || fail "docker stop exit code $code"
docker logs "$NAME" 2>&1 | grep -q "shutdown complete" || fail "no clean shutdown in the logs"
docker run -d --name "$NAME-2" --read-only -e TIDEDB_ADVERTISE="$NAME-2:7071" -v "$VOL:/var/lib/tidedb" "$IMAGE" >/dev/null
for _ in $(seq 1 60); do cli "$NAME-2" health >/dev/null 2>&1 && break; sleep 0.5; done
value=$(cli "$NAME-2" get image-check 2>/dev/null)
[[ $value == "survives restarts" ]] || fail "data lost across containers (got '$value')"
echo "    ok: exit code 0, data readable from a new container"

echo "==> 4. size"
mb=$(docker run --rm --user 0 --entrypoint sh "$IMAGE" -c 'du -sxm / 2>/dev/null | cut -f1')
(( mb < 150 )) || fail "image is $mb MB unpacked"
echo "    ok: $mb MB unpacked"
echo "all image checks passed"
