#!/usr/bin/env bash
# Checks the behaviour of a TideDB container image.
#
#   scripts/check-image.sh [image]        # default: tidedb:local
#
# 1. refuses to start without TIDEDB_ADVERTISE, with a helpful message
# 2. runs as UID 10001 with a read-only root filesystem and becomes healthy
# 3. `docker stop` exits 0, and data survives into a new container on the same volume
# 4. is smaller than 150 MB unpacked
# 5. becomes healthy with TLS on the client API (certificates from `tidedb certs` in the image)
# 6. contains the three binaries and no Rust toolchain; the operator prints the chart's CRD
# 7. has CA certificates, so the CLI can reach object storage over HTTPS
set -euo pipefail
IMAGE=${1:-tidedb:local}
NAME=tidedb-check-$$
VOL=tidedb-check-$$
cleanup() {
  docker rm -f "$NAME" "$NAME-2" "$NAME-tls" >/dev/null 2>&1 || true
  docker volume rm -f "$VOL" "$VOL-tls" >/dev/null 2>&1 || true
}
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

echo "==> 5. healthy with TLS on the client API"
# A new volume mounted at /var/lib/tidedb is owned by the image's user, so `tidedb certs` can
# write there; the server then reads the files from /etc/tidedb/tls.
certs() { docker run --rm -v "$VOL-tls:/var/lib/tidedb" --entrypoint tidedb "$IMAGE" certs "$@" >/dev/null; }
certs ca --out /var/lib/tidedb
certs node --ca /var/lib/tidedb --out /var/lib/tidedb --name node --host "$NAME-tls"
docker run -d --name "$NAME-tls" --read-only --cap-drop ALL --security-opt no-new-privileges \
  -e TIDEDB_ADVERTISE="$NAME-tls:7071" -e TIDEDB_TLS=client \
  -e TIDEDB_TLS_CERT=/etc/tidedb/tls/node.crt -e TIDEDB_TLS_KEY=/etc/tidedb/tls/node.key \
  -e TIDEDB_NODE=https://localhost:7070 -e TIDEDB_CA_CERT=/etc/tidedb/tls/ca.crt \
  -v "$VOL-tls:/etc/tidedb/tls:ro" --tmpfs /var/lib/tidedb:uid=10001,gid=10001 "$IMAGE" >/dev/null
for _ in $(seq 1 60); do
  [[ $(docker inspect -f '{{.State.Health.Status}}' "$NAME-tls") == healthy ]] && break
  sleep 1
done
[[ $(docker inspect -f '{{.State.Health.Status}}' "$NAME-tls") == healthy ]] || fail "TLS container did not become healthy"
docker exec "$NAME-tls" tidedb --node 127.0.0.1:7070 health >/dev/null 2>&1 && fail "plain HTTP was answered on the TLS port"
echo "    ok: healthy over HTTPS, plain HTTP refused"

echo "==> 6. binaries, and the operator's CRD"
bins=$(docker run --rm --entrypoint sh "$IMAGE" -c 'ls /usr/local/bin; for t in cargo rustc; do command -v "$t" || true; done')
[[ $bins == $'tidedb\ntidedb-operator\ntidedb-server' ]] || fail "unexpected binaries or toolchain: $bins"
docker run --rm --read-only --entrypoint tidedb-operator "$IMAGE" crd |
  diff -u "$(dirname "$0")/../deploy/helm/tidedb/crds/tidedbclusters.yaml" - >&2 ||
  fail "tidedb-operator crd differs from the chart's CRD"
echo "    ok: $(tr '\n' ' ' <<<"$bins")and no toolchain; tidedb-operator crd matches the chart"
echo "==> 7. CA certificates for object storage"
# Without system CA certificates the CLI cannot even build an HTTPS client; with them it gets as
# far as connecting (to a port where nothing listens).
out=$(docker run --rm --read-only -e AWS_ACCESS_KEY_ID=check -e AWS_SECRET_ACCESS_KEY=check \
  --entrypoint tidedb "$IMAGE" restore --from s3://bucket/x --s3-endpoint https://127.0.0.1:1 2>&1 || true)
[[ $out == *"cannot reach object storage at https://127.0.0.1:1/"* ]] || fail "HTTPS client for object storage: $out"
docker run --rm --entrypoint test "$IMAGE" -s /etc/ssl/certs/ca-certificates.crt || fail "no CA bundle"
echo "    ok: CA bundle present, HTTPS client for object storage builds"
echo "all image checks passed"
