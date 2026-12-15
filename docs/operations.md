# Operating TideDB

How to run, configure and look after TideDB nodes. To learn how the system works, see
[architecture.md](architecture.md).

## Running a single node

From a source checkout, in a development container shell (`scripts/dev`):

```bash
cargo build --release -p tidedb-node -p tidedb-cli
"$CARGO_TARGET_DIR/release/tidedb-server" --data-dir ./data/node1
```

The node listens for clients on `127.0.0.1:7070` and for other nodes on `127.0.0.1:7071`.
Both bind to localhost by default, so nothing is reachable from other machines until you
choose to expose it.

```bash
curl -X PUT --data 'alice' http://127.0.0.1:7070/v1/kv/user:1
curl http://127.0.0.1:7070/v1/kv/user:1          # -> alice
curl -X DELETE http://127.0.0.1:7070/v1/kv/user:1
curl http://127.0.0.1:7070/health/ready
```

To expose the node, bind to all interfaces and tell peers which address to use:

```bash
tidedb-server --listen 0.0.0.0:7070 --peer-listen 0.0.0.0:7071 --advertise 10.0.0.5:7071
```

## Configuration reference

Every setting can be given as a flag or as an environment variable. A flag wins over the
environment variable, which wins over the default. The node checks the settings at startup
and exits with code 2 and a message naming the bad setting if one is invalid.

| Flag | Environment variable | Default | Meaning |
|---|---|---|---|
| `--listen` | `TIDEDB_LISTEN` | `127.0.0.1:7070` | Address of the client HTTP API (`/v1/...`, `/health/...`) |
| `--peer-listen` | `TIDEDB_PEER_LISTEN` | `127.0.0.1:7071` | Address of the node-to-node API (gossip, replication, repair) |
| `--advertise` | `TIDEDB_ADVERTISE` | the bound --peer-listen address | Peer address other nodes use to reach this node, as host:port |
| `--advertise-client` | `TIDEDB_ADVERTISE_CLIENT` | the bound --listen address | Client API address shown in cluster status |
| `--data-dir` | `TIDEDB_DATA_DIR` | `./data` | Directory for SSTables, the write-ahead log, hints and the node identity |
| `--cluster-name` | `TIDEDB_CLUSTER_NAME` | `tidedb` | Name of the cluster. A node refuses to join a cluster with a different name |
| `--seeds` | `TIDEDB_SEEDS` | empty | Comma-separated peer addresses of seed nodes used to join the cluster. Empty, or only this node's own address: start a new cluster |
| `--replication-factor` | `TIDEDB_REPLICATION_FACTOR` | `3` | Number of copies of every key (N). Must be the same on every node |
| `--vnodes` | `TIDEDB_VNODES` | `128` | Positions on the hash ring per node (virtual nodes). Must be the same on every node |
| `--request-timeout-ms` | `TIDEDB_REQUEST_TIMEOUT_MS` | `2000` | Time a coordinator waits for replicas before failing a request |
| `--gossip-interval-ms` | `TIDEDB_GOSSIP_INTERVAL_MS` | `1000` | Time between gossip rounds |
| `--failure-timeout-ms` | `TIDEDB_FAILURE_TIMEOUT_MS` | `5000` | A peer with no new heartbeat for this long is marked down |
| `--hint-interval-ms` | `TIDEDB_HINT_INTERVAL_MS` | `10000` | Time between attempts to deliver stored hints |
| `--max-hint-window-secs` | `TIDEDB_MAX_HINT_WINDOW_SECS` | `10800` | Hints older than this are dropped; anti-entropy repairs those keys instead |
| `--max-hint-bytes` | `TIDEDB_MAX_HINT_BYTES` | `67108864` | Largest hint file per target node |
| `--repair-interval-secs` | `TIDEDB_REPAIR_INTERVAL_SECS` | `600` | Time between background anti-entropy repairs. 0 disables periodic repair |
| `--repair-pause-ms` | `TIDEDB_REPAIR_PAUSE_MS` | `10` | Pause between ranges during repair, so repair yields to client traffic |
| `--wal-sync` | `TIDEDB_WAL_SYNC` | `always` | When the write-ahead log is forced to disk |
| `--wal-sync-interval-ms` | `TIDEDB_WAL_SYNC_INTERVAL_MS` | `100` | Fsync period for --wal-sync interval |
| `--memtable-bytes` | `TIDEDB_MEMTABLE_BYTES` | `4194304` | Memtable size that triggers a flush to an SSTable |
| `--compaction-threshold` | `TIDEDB_COMPACTION_THRESHOLD` | `4` | Number of similar-sized SSTables that triggers a compaction |
| `--gc-grace-secs` | `TIDEDB_GC_GRACE_SECS` | `864000` | Tombstone grace period. Tombstones older than this are purged by compaction. A node down for longer than this must be wiped before it rejoins |
| `--max-clock-drift-ms` | `TIDEDB_MAX_CLOCK_DRIFT_MS` | `60000` | Warn when a received timestamp is this far ahead of the local clock |
| `--drain-timeout-ms` | `TIDEDB_DRAIN_TIMEOUT_MS` | `10000` | On shutdown, time to let in-flight requests finish |
| `--left-retention-secs` | `TIDEDB_LEFT_RETENTION_SECS` | `259200` | How long a removed node is remembered, so stale gossip cannot bring it back |
| `--tls` | `TIDEDB_TLS` | `off` | Which APIs use TLS: `client` (HTTPS client API), `peer` (mutual TLS between nodes), `all` or `off`. See [TLS](#tls) |
| `--tls-cert` | `TIDEDB_TLS_CERT` | none | The node's certificate chain, PEM. It must name every address the node is reached by. Required unless `--tls off` |
| `--tls-key` | `TIDEDB_TLS_KEY` | none | The private key for --tls-cert, PEM. Required unless `--tls off` |
| `--tls-ca` | `TIDEDB_TLS_CA` | none | CA certificate(s) that sign the cluster's node certificates, PEM. Required for `--tls peer` and `all` |
| `--log-format` | `TIDEDB_LOG_FORMAT` | `text` | Log format |
| `--log-level` | `TIDEDB_LOG_LEVEL` | $RUST_LOG, else info | Log level or filter, e.g. `info` or `tidedb_node=debug` |
| `--unsafe-no-fsync` | `TIDEDB_UNSAFE_NO_FSYNC` | off | UNSAFE: never fsync. A power loss or OS crash loses data. For tests and throwaway clusters only |

`--replication-factor`, `--vnodes` and `--cluster-name` must be the same on every node. A
node with different values is refused when it tries to join.

## Data directory

```
<data-dir>/
  node.json     node ID, cluster name, generation (restart counter), last-seen time
  LOCK          held while the process runs, so two processes cannot share the directory
  MANIFEST      the list of live SSTables
  wal/          write-ahead log segments
  sst/          SSTables (immutable sorted data files)
  hints/        writes held for nodes that were down
```

Back up a node by stopping it (or snapshotting the volume) and copying the whole directory.
Never copy `node.json` to another node: two nodes with the same ID corrupt the ring.

## Health checks

| Endpoint | Returns `200` when | Use it for |
|---|---|---|
| `GET /health/live` | the process is running | liveness probe: restart the process if this fails |
| `GET /health/ready` | storage has recovered and the node has joined the cluster | readiness probe: send traffic only when this passes |

While a node replays its write-ahead log after a crash, `live` is `200` and `ready` is `503`.
Client requests in that window get `503 unavailable`.

## Logs

Logs go to stdout, one line per event. Every line has a timestamp, level, node ID and
message. Use `--log-format json` for log shippers (one JSON object per line, with top-level
`timestamp`, `level`, `node_id`, `message`, `target` and the event's fields). Set the
verbosity with `--log-level debug` or `RUST_LOG=tidedb_node=debug,info`.

Events worth alerting on:

| Message contains | Meaning |
|---|---|
| `received a timestamp far ahead of the local clock` | clock skew; check NTP on all nodes |
| `longer than the tombstone grace period` | the node was down too long; see the runbook below |
| `corrupt file` | a data file failed its checksum; the node refuses to start |
| `background flush or compaction failed` | storage problem, usually a full disk |

## Shutdown

On `SIGTERM` or `SIGINT` (Ctrl-C) the node:

1. Reports not ready (`/health/ready` returns `503`).
2. Stops accepting connections.
3. Lets in-flight requests finish, for at most `--drain-timeout-ms`.
4. Flushes the memtable to disk.
5. Exits with code 0.

Acknowledged writes are durable even without a clean shutdown (`kill -9`, power loss with
`--wal-sync always`). The write-ahead log is replayed on the next start.

## Maintenance

### Repair

Repair runs on its own every `--repair-interval-secs`. To run one now on a node (for example
after an outage):

```bash
curl -X POST http://127.0.0.1:7070/v1/admin/repair
# {"ranges_compared":142,"ranges_in_sync":140,"records_transferred":2,"errors":0}
```

`errors` counts (range, peer) pairs that could not be compared, usually because the peer is
down. Run repair again once it is back.

### Cleanup

After adding nodes, free the disk space the existing nodes no longer need. Run cleanup on
each old node, one at a time:

```bash
curl -X POST http://127.0.0.1:7070/v1/admin/cleanup
# {"records_removed":1234}
```

## Runbook: a node was down longer than the grace period

**Symptom:** at startup the node logs `... was down for Ns, longer than the tombstone grace
period ...`.

**Why it matters:** while it was away, other replicas may have purged tombstones for keys
that were deleted. This node may still hold the old values. Repair would copy them back and
the deleted keys would reappear.

**Fix:** rejoin the node as a brand-new node.

1. Stop the node.
2. On a live node, remove the old member: `curl -X POST http://<live-node>:7070/v1/admin/remove/<old-node-id>`
   (see *Remove a dead node* below).
3. Delete the node's data directory (`rm -rf <data-dir>`). This gives it a new node ID.
4. Start it again with the same seeds. It joins as a new node and streams its data from the
   other replicas.

To stay safe, repair every node at least once per grace period. The default 10-minute repair
interval is far inside the 10-day default.

## Runbook: add a node

1. Start the new node with the same `--cluster-name`, `--replication-factor` and `--vnodes`,
   and `--seeds` pointing at one or more existing nodes:

   ```bash
   tidedb-server --data-dir /var/lib/tidedb --listen 0.0.0.0:7070 --peer-listen 0.0.0.0:7071 \
     --advertise 10.0.0.14:7071 --seeds 10.0.0.11:7071,10.0.0.12:7071
   ```

2. Wait until `GET /health/ready` on the new node returns `200`. It only becomes ready after
   it has streamed its share of the data.
3. Check `GET /v1/cluster` on any node: the new member is `up` and the ring shares rebalanced.
4. Run cleanup on each of the old nodes, one at a time, to free the space they no longer need.

Add nodes one at a time. Wait for each to become ready before starting the next.

## Runbook: decommission a node (planned removal)

1. Make sure the cluster keeps at least `--replication-factor` nodes after the removal, and
   that all other nodes are `up`.
2. Send the request to the node that should leave:

   ```bash
   curl -X POST http://<leaving-node>:7070/v1/admin/decommission
   # {"operation":"decommission","status":"completed","detail":"1234 records handed over; ..."}
   ```

3. The node hands its data over, marks itself `left` and exits with code 0.
4. Check `GET /v1/cluster` on another node: the member shows `left`.
5. If the response is an error, nothing was lost. The node stays `up`. Fix the cause
   (usually a down peer) and try again.

## Runbook: remove a dead node

Use this only when a node is gone for good (dead disk, deleted VM). For a node that will come
back, do nothing: hints and repair catch it up.

1. Confirm it is `down` on every live node (`GET /v1/cluster`).
2. On any live node:

   ```bash
   curl -X POST http://<live-node>:7070/v1/admin/remove/<dead-node-id>
   ```

3. The nodes that take over its ranges pull them from the remaining replicas.
4. **Wait for that repair to finish before removing another node.** Until it does, some keys
   have one copy fewer than usual. Run `POST /v1/admin/repair` on each node and check that
   `errors` is `0`.
5. To replace the machine, start a fresh node (empty data directory) as in *Add a node*.

A removed node can never rejoin with its old identity. If it comes back, seeds refuse it
and it exits. Wipe its data directory to bring it back as a new node.
