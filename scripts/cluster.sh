#!/usr/bin/env bash
# Runs a local 3-node TideDB cluster from the release build, for demos and experiments.
#
#   scripts/cluster.sh up            build (if needed) and start nodes 1-3, wait until ready
#   scripts/cluster.sh status        show the cluster as seen by the first live node
#   scripts/cluster.sh kill <n>      kill node n with SIGKILL (simulates a crash)
#   scripts/cluster.sh stop <n>      stop node n gracefully (SIGTERM)
#   scripts/cluster.sh start <n>     start node n again (same data directory)
#   scripts/cluster.sh logs <n>      follow node n's log
#   scripts/cluster.sh down          stop every node gracefully
#   scripts/cluster.sh clean         stop every node and delete .cluster/ (all data)
#
# Node n listens for clients on 127.0.0.1:70n0 (7070, 7080, 7090) and for peers on 70n1.
# Node 1 is on the CLI's default address, so `tidedb get k` talks to it.
set -euo pipefail
cd "$(dirname "$0")/.."

ROOT=.cluster
# Cargo builds into CARGO_TARGET_DIR when it is set (the development container sets it).
BIN=${CARGO_TARGET_DIR:-target}/release
SERVER=$BIN/tidedb-server
CLI=$BIN/tidedb
NODES=(1 2 3)
SEED=127.0.0.1:7071

client_port() { echo $((7060 + 10 * $1)); }
peer_port() { echo $((7061 + 10 * $1)); }
pid_file() { echo "$ROOT/node$1/pid"; }

running() {
  local f; f=$(pid_file "$1")
  [[ -f $f ]] && kill -0 "$(cat "$f")" 2>/dev/null
}

build() {
  if [[ ! -x $SERVER || ! -x $CLI || -n ${REBUILD:-} ]]; then
    echo "building release binaries..."
    cargo build --release --quiet -p tidedb-node -p tidedb-cli
  fi
}

start_node() {
  local n=$1
  if running "$n"; then echo "node $n is already running"; return; fi
  mkdir -p "$ROOT/node$n"
  # TIDEDB_EXTRA_ARGS holds several flags, so it is split into words on purpose.
  # shellcheck disable=SC2086
  nohup "$SERVER" \
    --data-dir "$ROOT/node$n/data" \
    --listen "127.0.0.1:$(client_port "$n")" \
    --peer-listen "127.0.0.1:$(peer_port "$n")" \
    --seeds "$SEED" \
    ${TIDEDB_EXTRA_ARGS:-} \
    >>"$ROOT/node$n/log" 2>&1 &
  echo $! >"$(pid_file "$n")"
  echo "node $n started (pid $!, client 127.0.0.1:$(client_port "$n"))"
}

wait_ready() {
  local n=$1 url
  url="http://127.0.0.1:$(client_port "$1")/health/ready"
  for _ in $(seq 1 100); do
    if curl -sf "$url" >/dev/null 2>&1; then echo "node $n is ready"; return 0; fi
    if ! running "$n"; then echo "node $n exited; see $ROOT/node$n/log" >&2; tail -5 "$ROOT/node$n/log" >&2; return 1; fi
    sleep 0.1
  done
  echo "node $n did not become ready in 10s; see $ROOT/node$n/log" >&2
  return 1
}

signal_node() {
  local n=$1 sig=$2
  if ! running "$n"; then echo "node $n is not running"; return; fi
  local pid; pid=$(cat "$(pid_file "$n")")
  kill "-$sig" "$pid"
  for _ in $(seq 1 150); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
  rm -f "$(pid_file "$n")"
  echo "node $n stopped ($sig)"
}

status() {
  for n in "${NODES[@]}"; do
    if running "$n"; then "$CLI" --node "127.0.0.1:$(client_port "$n")" cluster status; return; fi
  done
  echo "no node is running"
}

need_n() { [[ ${1:-} =~ ^[1-3]$ ]] || { echo "usage: $0 $2 <1|2|3>" >&2; exit 2; }; }

case ${1:-} in
  up)
    build
    for n in "${NODES[@]}"; do start_node "$n"; wait_ready "$n"; done
    sleep 1
    status
    ;;
  status) status ;;
  kill) need_n "${2:-}" kill; signal_node "$2" KILL ;;
  stop) need_n "${2:-}" stop; signal_node "$2" TERM ;;
  start | restart) need_n "${2:-}" start; build; start_node "$2"; wait_ready "$2" ;;
  logs) need_n "${2:-}" logs; tail -f "$ROOT/node$2/log" ;;
  down) for n in "${NODES[@]}"; do signal_node "$n" TERM; done ;;
  clean) for n in "${NODES[@]}"; do signal_node "$n" TERM; done; rm -rf "$ROOT"; echo "removed $ROOT" ;;
  *) sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac
