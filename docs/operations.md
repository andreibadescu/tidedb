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
| `--replication-factor` | `TIDEDB_REPLICATION_FACTOR` | `3` | Copies of every key: a number N (N copies in each region; without regions, N copies), or a list `REGION=N,...` such as `eu-west=3,us-east=2` (regions not listed hold none). Must be the same on every node. See [Regions](#regions) |
| `--vnodes` | `TIDEDB_VNODES` | `128` | Positions on the hash ring per node (virtual nodes). Must be the same on every node |
| `--zone` | `TIDEDB_ZONE` | none | Failure domain of this node (a rack or availability zone): the copies of a key go to different zones first. Fixed when the data directory is created. See [Zones](#zones) |
| `--region` | `TIDEDB_REGION` | none | Region of this node (a data centre, far from the others; zones are places inside it): each region holds its own copies. Fixed when the data directory is created. See [Regions](#regions) |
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
| `--auth-tokens` | `TIDEDB_AUTH_TOKENS` | none | Token file: turns on authentication of client requests. One token per line as `NAME ROLE sha256:HEX`; re-read when it changes. Without it the client API is open. See [Authentication](#authentication) |
| `--log-format` | `TIDEDB_LOG_FORMAT` | `text` | Log format |
| `--log-level` | `TIDEDB_LOG_LEVEL` | $RUST_LOG, else info | Log level or filter, e.g. `info` or `tidedb_node=debug` |
| `--unsafe-no-fsync` | `TIDEDB_UNSAFE_NO_FSYNC` | off | UNSAFE: never fsync. A power loss or OS crash loses data. For tests and throwaway clusters only |

`--replication-factor`, `--vnodes` and `--cluster-name` must be the same on every node. A
node with different values is refused when it tries to join.

## Zones

A **zone** is anything that can fail as a whole: a rack (one power supply, one switch), a room or
a cloud availability zone. Give each node the zone it runs in with `--zone` (`TIDEDB_ZONE`), for
example `--zone eu-west-1a`: at most 64 ASCII letters, digits, `-`, `_` and `.`.

The N copies of each key then go to N different zones when there are that many. With
`--replication-factor 3` and three zones, every key has one copy in each zone, so losing a whole
zone leaves two of the three copies: every key can still be read and written at `quorum`. With
two zones, each key has copies in both (two in one, one in the other); losing the zone with two
copies of a key loses `quorum` for that key. Nodes without a zone count as one zone, so a
cluster without zones places keys exactly as before.

Rules of thumb:

- Run **at least N zones** (three for the default replication factor) for the zone-loss
  guarantee.
- Keep **the same number of nodes in each zone**. Copies follow zones, not nodes: with zones of
  1, 1 and 2 nodes, the single nodes hold a copy of every key and the other two half each.
- Check the placement in `tidedb cluster status`: the `ZONE` column shows each member's zone
  (`-` without one), and `GET /v1/cluster` gives it as `zone`.

A node's zone is stored in its data directory (`node.json`) on first start and cannot change: a
start with another zone fails with both names. Moving a node to another zone would change the
copies of many keys at once, with no data streamed to them. To move a node, decommission it and
add it again with an empty data directory and the new zone.

**Upgrade first.** Nodes of version 0.2 and earlier do not know zones and would place keys without
them. Upgrade every node (a rolling restart is fine: newer nodes and 0.2 nodes understand each
other's messages) before you start any node with a zone.

**On Kubernetes.** Install the Helm chart with `topology.fromNodeLabels=true`: each pod then takes
its zone and region from its node's `topology.kubernetes.io/zone` and
`topology.kubernetes.io/region` labels, and the pods are spread across zones. See
[Zones and regions in the chart](deployment.md#zones-and-regions-in-the-chart).

### Runbook: add zones to a running cluster

Existing nodes keep the zone they were created with (none), so a cluster moves to zones one
node at a time, using the ordinary join and decommission:

1. Upgrade every node to a version with zones.
2. Add a node with `--zone` (see [Runbook: add a node](#runbook-add-a-node)) and wait until it
   is ready. It streams the copies it now holds first; the first node of a new zone holds a copy
   of every key while it is the zone's only node, so give it room.
3. Decommission one old node (see
   [Runbook: decommission a node](#runbook-decommission-a-node-planned-removal)).
4. Repeat until every node has a zone and the zones have the same number of nodes, then run
   cleanup on each node.

Each step moves at most one copy of any key, the same as any join or leave, so `quorum` reads
and writes keep working throughout.

## Regions

A **region** is a place far from the others: a data centre or a cloud region, tens of
milliseconds away. Zones are places inside a region. Give each node its region with `--region`
(`TIDEDB_REGION`), with the same naming rules as zones, for example
`--region eu-west --zone eu-west-1a`.

**Copies per region.** With regions, `--replication-factor` says how many copies each region
keeps:

| `--replication-factor` | Copies |
| --- | --- |
| `3` | 3 in every region (without regions: 3, as always) |
| `eu-west=3,us-east=2` | 3 in `eu-west`, 2 in `us-east`, none in any other region |

Inside each region the copies go to different zones first, as described under [Zones](#zones).
With a list, every node needs a region the list names: a node without a region, or in a region
the list leaves out, refuses to start (it could never hold data). The setting must be the same on
every node, and a node with another one is refused when it joins. A cluster without regions is
one region, so it places keys exactly as before.

`GET /v1/cluster` gives each member's `region` and the setting as `replication`;
`tidedb cluster status` shows a `REGION` column and the setting in its first line.

**Choosing a consistency level.** Writes always go to every copy in every region. The level only
decides how many answers the coordinator (the node the client talks to) waits for:

| Level | Waits for | If a whole region is lost |
| --- | --- | --- |
| `one` | any 1 copy | works |
| `local_quorum` | a majority of the copies in the coordinator's region | works in the other regions |
| `quorum` | a majority of all copies, in all regions | works only if the remaining regions hold a majority of the copies |
| `all` | every copy | fails |

`local_quorum` answers at the speed of the coordinator's own region: it never waits for, and a
read never even asks, another region. Two requests at `local_quorum` coordinated in the same
region see each other (their majorities overlap), but a read in another region can return an
older value until the write has arrived there. The other regions get the write from the write
itself, from hints when a region was unreachable (delivered when it is back, within the hint
window), and from anti-entropy repair, which compares every copy of a range whatever its region.
Use `quorum` when a read in any region must see the latest write; with two regions of 3 copies
each it needs 4 answers, so it waits for the other region on every request.

`local_quorum` through a node whose region holds no copy of the key fails with
`503 unavailable` and says so. That happens only while the first node of a new region is still
joining: its region holds no copies until the node is up.

**Adding a region.** With a single number, a new region is an ordinary join: start its first
node with `--region` and the same `--replication-factor`. That node holds a copy of every key
while it is its region's only node, and streams them all before it is ready, so give it room;
add the region's other nodes one at a time. Changing a list of regions on a running cluster is
not supported: it would move many copies at once. Plan the list when the cluster is created.

A node's region is stored in `node.json` like its zone and cannot change; to move a node,
decommission it and add it again with an empty data directory.

**Upgrade first.** As with zones, 0.2 nodes do not know regions. A node logs a warning (at most
once a minute) when it hears from a 0.2 node while zones or regions are in use:
`a node of version 0.2 is in the cluster: it ignores zones and regions ...`. Upgrade every node
before giving any node a zone or a region.

## TLS

TLS encrypts traffic and lets each side check who it is talking to with *certificates*. A
certificate holds a public key and the names it is valid for (host names, IP addresses), and is
signed by a *certificate authority* (CA). Whoever trusts the CA trusts every certificate it
signed. A TideDB cluster has its own CA and one certificate per node.

`--tls` picks which APIs use it:

| `--tls` | Client API (7070) | Peer API (7071) |
|---|---|---|
| `off` (default) | plain HTTP | plain HTTP |
| `client` | HTTPS | plain HTTP |
| `peer` | plain HTTP | mutual TLS |
| `all` | HTTPS | mutual TLS |

*Mutual* TLS on the peer API means both sides show a certificate signed by the cluster's CA
(`--tls-ca`). A node without one (another CA, no certificate, or `--tls off`) is refused during
the handshake, before any request is read, so it can neither join, send replicas nor read data.
A node calling a peer also checks that the peer's certificate names the address it dialled
(its advertised address, from the seed list or gossip), so a stolen certificate only works at
the addresses written in it.

One certificate serves both APIs and both directions, so it must be valid for server and client
authentication and name every address the node is reached by: its `--advertise` host, the host
clients use, and `localhost` for the container health check. TLS 1.2 and 1.3 are accepted. A
client that sends plain HTTP to a TLS port gets no HTTP answer, only a failed handshake.

### Set up TLS

`tidedb certs` creates the CA and node certificates (ECDSA P-256 keys, no OpenSSL needed):

```bash
tidedb certs ca --out certs                    # certs/ca.crt (public) and certs/ca.key (secret)
tidedb certs node --ca certs --out certs --name node-1 --host node-1.example.internal --host 10.0.0.5
tidedb certs node --ca certs --out certs --name node-2 --host node-2.example.internal --host 10.0.0.6
```

Each node certificate names its `--host` values plus `localhost` and `127.0.0.1`, and is valid
for 825 days (`--days`); the CA for 3650. Private keys are written with mode `0600`, and the
commands never overwrite a file. Keep `ca.key` off the nodes: it is only needed to sign new
certificates.

Start every node with the same mode and CA:

```bash
tidedb-server --tls all --tls-cert certs/node-1.crt --tls-key certs/node-1.key --tls-ca certs/ca.crt \
  --listen 0.0.0.0:7070 --peer-listen 0.0.0.0:7071 --advertise node-1.example.internal:7071 ...
tidedb --node https://node-1.example.internal:7070 --ca-cert certs/ca.crt cluster status
```

The CLI trusts the system's CA certificates plus `--ca-cert` (`TIDEDB_CA_CERT`). An address
without `https://` means plain HTTP. On a system without CA certificates (such as the container
image) HTTPS needs `--ca-cert`.

All nodes of a cluster must use the same `--tls` mode: changing it, or turning TLS on for a
running cluster, means restarting every node with the new setting (there is no mixed mode).

At startup the node checks the settings: a mode without its files exits with code 2 and names
the missing flag; a file that cannot be read or parsed, or a key that does not match the
certificate, stops the node before it listens, naming the file. So does a key file that other
users can read: only its owner may have access (mode `600` or `400`), except that a key owned by
root may also be readable by its group (`640` or `440`), which is how Kubernetes mounts Secret
files. PostgreSQL applies the same rule to its server key. The error shows the mode; fix it
with `chmod 600 node.key` (or, for a Kubernetes Secret volume, `defaultMode: 0440`). Failed handshakes are logged at
debug level (scanners and plain HTTP on an exposed port are normal) and counted in
`tidedb_tls_handshake_failures_total{api="client"|"peer"}`. A peer counter that keeps rising
means a node with the wrong CA or an expired certificate is trying to reach the cluster; run
with `--log-level tidedb_node=debug` to see the address and the reason.

### Runbook: rotate certificates

Certificates are read at startup, so a new certificate takes effect when the node restarts.

1. Before the old certificates expire, create new node certificates with the same CA and
   `--host` values (`tidedb certs node ... --name node-1-2027`).
2. Replace each node's `--tls-cert` and `--tls-key` files and restart the nodes one at a time,
   waiting for `/health/ready` (and `tidedb cluster status` showing every node `up`) before the
   next one. Peers accept the new certificate at once, because the CA is unchanged.

To replace the CA itself, nodes must trust both CAs during the switch: put the old and the new
CA certificate in one `--tls-ca` file and restart every node; then give every node a
certificate from the new CA and restart them again; finally remove the old CA from the file and
restart once more. Clients need the new CA in `--ca-cert` before the second step.

## Authentication

Without authentication, anyone who can reach a node's client port can read and write every key
and run the admin operations. `--auth-tokens FILE` turns authentication on: every request to the
client API, except the health probes, must then carry a **token**, a long random secret, in the
standard header `Authorization: Bearer <token>`. Each token has a **role** that limits what it
may do. The peer API is not affected; mutual TLS (`--tls peer`) decides who may act as a node.

| Role | Allows |
|---|---|
| `monitor` | `GET /metrics` and `GET /v1/cluster` (Prometheus, dashboards) |
| `read` | the above, plus reading keys and scanning them (exports) |
| `write` | the above, plus writing and deleting keys (applications) |
| `admin` | everything, including repair, cleanup, decommission and remove (operators) |

`GET` (and `HEAD`) `/health/live` and `/health/ready` stay open, so probes and the container
health check need no token; they only say "live" or "ready". Other methods on those paths are
treated like unknown endpoints: they need a token before they get their `405`.

### The token file

```
# NAME       ROLE     SHA-256 OF THE TOKEN
app          write    sha256:3b4f0c...   (64 lowercase hex digits)
prometheus   monitor  sha256:9a0c71...
ops          admin    sha256:51d2e8...
```

One token per line: a name (1 to 64 letters, digits, `.`, `_` or `-`, shown in logs), a role,
and `sha256:` followed by the SHA-256 of the token. Blank lines and lines starting with `#` are
ignored. The file holds only hashes, so a copy of it does not let anyone in, but it decides who
may do what: keep it writable only by its owner. The node refuses a token file that its group or
other users may write (mode `664`, `666` and the like), since whoever can write it can give
themselves an admin token; `644`, `640`, `600` and `440` are fine. Kubernetes mounts Secrets
read-only (the chart uses `440`).

A file that cannot be read, that its group or other users may write, has a bad line, repeats a
name or a hash, or lists no tokens stops the node at startup, naming the file and the line (or
its mode). On a reload the same problems are logged and the previous tokens stay in effect.

**Changes take effect without a restart.** The node checks the file every 2 seconds. A changed,
valid file replaces the tokens at once (logged as `token file reloaded`). A changed file that
cannot be read or parsed is logged once as an error and ignored: the previous tokens stay in
effect until the file is fixed, and `tidedb_auth_token_file_valid` drops to 0 (alert on it, so a
revocation that did not take effect is noticed). Replace the file atomically, by writing a new
file and renaming it over the old one, so the node never reads half of it.

### Set up authentication

`tidedb token create` makes a token (`tdb_` and 64 hex digits, 256 random bits), writes it to a
file only you can read (mode `600`, never overwritten), and prints the line for the token file,
never the token itself:

```bash
tidedb token create --name ops --role admin --out ops.token >> tokens
tidedb token create --name app --role write --out app.token >> tokens
tidedb token create --name prometheus --role monitor --out prometheus.token >> tokens
tidedb-server --auth-tokens tokens --tls all ...      # the same file on every node
```

Tokens made with other tools work too: the line is the name, the role and the token's SHA-256
(`printf %s "$TOKEN" | sha256sum`). Use long random tokens; a short one can be guessed.

The CLI sends the token from the file named by `--token-file` (`TIDEDB_TOKEN_FILE`) or from
`TIDEDB_TOKEN`; giving both is an error. An empty (or whitespace-only) `TIDEDB_TOKEN` counts as
unset, so `TIDEDB_TOKEN=` in an environment file means "no token". There is no `--token` flag,
because command lines are visible to other users of the machine and end up in shell history.
The CLI warns (and carries on) when the token file can be read by other users, or by its group
unless the file is owned by root (as Kubernetes mounts Secrets): `chmod 600` it.

```bash
export TIDEDB_TOKEN_FILE=ops.token
tidedb cluster status
TIDEDB_TOKEN_FILE=app.token tidedb put user:42 '{"name":"Ada"}'
tidedb --token-file prometheus.token metrics       # /metrics with a token
```

Applications send the header themselves, for example `curl -H "Authorization: Bearer $(cat
app.token)" https://node-1:7070/v1/kv/user:42`. Prometheus reads it from a file with
`authorization: { credentials_file: prometheus.token }` in the scrape config.

**Use it with TLS.** Tokens travel in the request headers: without `--tls client` (or `all`)
anyone on the network path can copy them, and without `--tls peer` anything that reaches the
peer port can still read and write replicas as if it were a node. A node with `--auth-tokens`
and a `--tls` mode other than `all` logs a warning at startup naming what is unprotected.

### Refused requests

| Situation | Answer |
|---|---|
| no `Authorization: Bearer` header | `401`, code `unauthorized`, "missing bearer token", header `WWW-Authenticate: Bearer realm="tidedb"` |
| a token whose hash is not in the file | `401`, code `unauthorized`, "invalid token" |
| a known token with too low a role | `403`, code `forbidden`, naming the token, its role and the role needed |

Unknown endpoints need a token too before they answer `404`. Refused requests never reach the
data and are counted in `tidedb_auth_failures_total{reason="missing"|"invalid"|"forbidden"}`
instead of `tidedb_requests_total`. `401`s are logged at debug level (noise on an exposed port);
`403`s at info with the token's name, and every admin operation is logged at info with the name
of the token that ran it. These log lines contain the request's method and path, and for key
requests the path contains the key: keep secrets out of key names, or protect the logs like the
data. Tokens themselves are never logged. The CLI turns a `401` into a hint: "set TIDEDB_TOKEN
or --token-file" without a token, "the node did not accept the token" with one.

### Runbook: add, revoke or rotate tokens

- **Add:** append the line from `tidedb token create` to the token file on every node (or to the
  Kubernetes Secret, see [deployment.md](deployment.md#authentication)). Nodes accept it within
  2 seconds.
- **Revoke** (a token leaked, a person left): delete its line on every node. Requests with it
  get `401` within 2 seconds; check `tidedb_auth_token_file_valid` is 1 on every node.
- **Rotate:** add a line for the new token, move the clients to it, then delete the old line.
  Tokens do not expire on their own.
- **Lost admin token:** the file holds only hashes, so the old token cannot be recovered. Create
  a new one and add its line; that needs write access to the file, not the old token.

## Data directory

```
<data-dir>/
  node.json     node ID, cluster name, generation (restart counter), last-seen time, zone
  members.json  the members this node knows, so a restart begins with the same ring
  LOCK          held while the process runs, so two processes cannot share the directory
  MANIFEST      the list of live SSTables
  wal/          write-ahead log segments
  sst/          SSTables (immutable sorted data files)
  hints/        writes held for nodes that were down
  snapshots/    snapshots taken for backups, until they are deleted (see Backups and restore)
```

Never copy `node.json` to another node: two nodes with the same ID corrupt the ring. To back up
the data, use `tidedb cluster snapshot` (below) rather than copying directories.

## Backups and restore

Replication protects against losing nodes, not against losing the cluster: a deleted volume or
namespace, a bad upgrade, or a mistaken `DELETE`, which is replicated like any write. A backup is
a copy of the data outside the cluster.

### What a backup is

`tidedb cluster snapshot --to DEST` asks every node for a **snapshot**: the node flushes its
memtable and hard-links its current SSTables into `<data-dir>/snapshots/<name>/` (a hard link is a
second name for the same file, so this takes milliseconds and no extra space). The CLI then copies
every node's files to `DEST/<name>/<node-id>/`, writes `DEST/<name>/backup.json` (every file's
size and SHA-256) last, and deletes the node snapshots. A backup without `backup.json` is
incomplete.

- **What it holds:** every write acknowledged before the command started, at any consistency
  level, with its timestamp; deletes as tombstones. Writes that run during the command may or may
  not be in it. To get an exact point in time, stop writing first.
- **Requirements:** every member that has not left must be `up` (otherwise the command refuses:
  a down node's snapshot would be missing); each node's advertised client address
  (`--advertise-client`) must be reachable from where the CLI runs (the Helm chart sets pod
  addresses; in the compose stack they are the host ports); with authentication, an `admin`
  token.
- **Cost on the nodes:** one flush each, no copy. While a snapshot exists it keeps the SSTables
  it links on disk even after compaction has replaced them, so the CLI deletes it after copying.

`DEST` is a directory or `s3://BUCKET/PREFIX` on any S3-compatible object storage:

| Setting | Meaning |
|---|---|
| `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` | credentials (required for `s3://`); `AWS_SESSION_TOKEN` for temporary ones |
| `AWS_REGION` (or `AWS_DEFAULT_REGION`) | region for the signature (default `us-east-1`) |
| `TIDEDB_S3_ENDPOINT` or the CLI's `--s3-endpoint` | `http(s)://host[:port]` of another S3-compatible store (default AWS); URLs are path-style (`ENDPOINT/BUCKET/KEY`) |
| the CLI's `--ca-cert` | also trusted for an `https://` endpoint, besides the system's CA certificates (the image has them) |

The credentials need `s3:PutObject` and `s3:GetObject` on the prefix, and `s3:ListBucket` on the
bucket (without it S3 answers `403` instead of `404` for the missing `backup.json` the command
checks for). Files stream from the nodes to the store without a local copy; one file can be at
most 5 GiB. In a directory the command claims `DEST/<name>` by creating it, so a name that exists
is refused. In object storage it can only check that `<name>/backup.json` does not exist yet:
after a failed run, objects of the incomplete backup stay under `<name>/`, so retry with another
`--name` (or delete that prefix first), and do not run two backups with the same name at once.
`--s3-endpoint` takes only the scheme, host and port: a path, query, fragment or user name is
refused. Use the bucket's encryption and lifecycle rules for encryption at rest and for
expiring old backups.

### Runbook: back up a cluster

```bash
export AWS_ACCESS_KEY_ID=... AWS_SECRET_ACCESS_KEY=... AWS_REGION=eu-west-1
tidedb cluster snapshot --to s3://my-backups/tidedb/prod
# copied node 017fc7a2-... (4 files)
# ...
# backup tidedb-20261215T180000Z: 3 nodes, 12 files, 48211456 bytes, at s3://my-backups/tidedb/prod/tidedb-20261215T180000Z
tidedb cluster snapshot --to /backups --name before-upgrade     # or to a directory
```

### Runbook: restore into a new cluster

Start the new cluster (any number of nodes, and a replication factor of your choice), then load
the backup through any of its nodes:

```bash
tidedb --node new-node-1:7070 restore --from s3://my-backups/tidedb/prod/tidedb-20261215T180000Z
# backup tidedb-20261215T180000Z of cluster tidedb: 3 nodes, every file checked
# loaded 1581 records (5 of them deletes) at all
# verified 1581 keys: every key matches the backup
```

1. Every file is checked against its size and SHA-256 first; one damaged file stops the restore
   before anything is loaded. Before any file is read or downloaded, the restore also checks the
   names in `backup.json`, because they become paths on the machine running it: node IDs must be
   UUIDs and files only `MANIFEST` or `sst/NNNNNN.sst`, so a crafted `backup.json` (with `..` or
   an absolute path) cannot make it read or write files outside the backup or the work
   directory. In a backup directory, a file reached through a symbolic link pointing outside it
   is refused too, and every SSTable a node's `MANIFEST` names must be listed (and so checked) in
   `backup.json`.
2. The snapshots of all nodes are merged: replicas hold copies of the same keys, and for each key
   the version with the highest timestamp wins.
3. The records are loaded with their original timestamps (`POST /v1/admin/load`) at `all` by
   default, so every replica has them without waiting for repair; `--consistency quorum` works
   with a node of the new cluster down. The nodes move their clocks past the loaded timestamps,
   so later writes win over restored data.
4. Every key is read back at `quorum` and compared (value and timestamp; deleted keys must be
   absent). Any difference fails the command and names up to 10 keys.

From object storage, the files are downloaded to a temporary directory first (`--work-dir`,
default `$TMPDIR`), which needs as much space as the backup and is deleted afterwards. A restore
into a cluster that already holds data merges by timestamp, like replication: newer data in the
cluster wins. `restore --verify-only` compares a cluster with a backup without loading anything,
for example to check a cluster restored earlier.

### On Kubernetes

Run the CLI from the image as a Job (or a CronJob for a schedule) in the cluster's namespace, with
the S3 credentials and the admin token from Secrets:

```yaml
apiVersion: batch/v1
kind: CronJob
metadata: {name: tidedb-backup}
spec:
  schedule: "17 2 * * *"
  concurrencyPolicy: Forbid
  jobTemplate:
    spec:
      backoffLimit: 0
      template:
        spec:
          restartPolicy: Never
          securityContext: {runAsNonRoot: true, runAsUser: 10001}
          containers:
            - name: backup
              image: ghcr.io/andreibadescu/tidedb:main   # backups are not in a release yet
              command: [tidedb, cluster, snapshot, --to, s3://my-backups/tidedb/prod]
              env:
                - {name: TIDEDB_NODE, value: "http://tidedb:7070"}
                - {name: TIDEDB_TOKEN, valueFrom: {secretKeyRef: {name: tidedb-backup, key: token}}}
                - {name: AWS_REGION, value: eu-west-1}
                - {name: AWS_ACCESS_KEY_ID, valueFrom: {secretKeyRef: {name: tidedb-backup, key: access-key}}}
                - {name: AWS_SECRET_ACCESS_KEY, valueFrom: {secretKeyRef: {name: tidedb-backup, key: secret-key}}}
              securityContext: {readOnlyRootFilesystem: true, allowPrivilegeEscalation: false, capabilities: {drop: [ALL]}}
```

With the chart's NetworkPolicy and `networkPolicy.clientFrom` set, allow the Job's pods to reach
the client port. A restore Job is the same with `restore --from ...` and an `emptyDir` mounted at
`/tmp` (the root filesystem is read-only).

### Snapshots left on nodes

`--keep`, or a CLI that was killed, leaves snapshots on the nodes. List and delete them (admin
token):

```bash
curl -s -H "Authorization: Bearer $TOKEN" http://node:7070/v1/admin/snapshots
curl -s -X DELETE -H "Authorization: Bearer $TOKEN" http://node:7070/v1/admin/snapshots/NAME
```

| Endpoint | What it does |
|---|---|
| `POST /v1/admin/snapshots` with `{"name": NAME}` | take a snapshot; `201` with its files; `409 conflict` if the name exists |
| `GET /v1/admin/snapshots` | list the snapshots (name, creation time, files and sizes) |
| `GET /v1/admin/snapshots/{name}/{file}` | download one listed file (`MANIFEST`, `sst/000042.sst`) |
| `DELETE /v1/admin/snapshots/{name}` | delete a snapshot |
| `POST /v1/admin/load?consistency=` | store a postcard-encoded list of records with their timestamps (up to 16 MiB); used by `restore` |

Names are 1 to 64 characters from `A-Z a-z 0-9 . _ -` and do not start with a dot.

## Exporting every key

`tidedb scan` lists every key of the cluster, a page at a time, and prints one JSON line per key
with its value in base64 and its timestamp (a `read` token is enough). Keys come in token order,
which looks random; sort the output if you need key order.

```bash
tidedb scan --consistency quorum > export.jsonl
# {"key":"user:42","value":"eyJuYW1lIjoiQWRhIn0=","timestamp":"1797269597197.0.25151394"}
tidedb scan --keys-only | grep -c '^user:'          # how many keys start with user:?
jq -r '.value | @base64d' export.jsonl | head -3    # values that are text
```

| Option | Meaning |
|---|---|
| `scan --keys-only` | print only the keys, one per line (a key that is not UTF-8 as `base64:` and its base64) |
| `scan --limit N` | records per page, 1 to 10,000 (default 1,000); a page also stops at about 4 MiB (a single larger record comes alone in its page) |
| `scan --cursor C` | start from a cursor instead of the beginning of the ring |
| `scan --consistency CL` | `one`, `quorum` (default), `all` or `local_quorum`, per page, as for reads |

**Runbook: a scan failed.** If a page fails (a node is down at `all`, a timeout), the lines already
printed are valid and the CLI prints the error and `resume with --cursor C` to stderr and exits
with code 1. Fix the cause or lower the consistency level, then continue with
`tidedb scan --cursor C ... >> export.jsonl`. A cursor stays valid when nodes join or leave.

**Cost.** A full scan reads every key from as many replicas as the level needs: about as costly
as reading every key once, plus one request per ring interval per replica (a three-node cluster
has a few hundred intervals). Run exports at `one` or `quorum`, off-peak on large clusters. A
scan is not a point-in-time copy: keys written or deleted while it runs may or may not appear.
For a consistent copy of the data use a [backup](#backups-and-restore).

The API is `GET /v1/scan?cursor=&limit=&consistency=&values=`; each page is
`{"records": [{"key", "value", "timestamp"}], "next": CURSOR | null}`, with `values=false` to
leave values out. A malformed cursor or a limit outside 1 to 10,000 gets `400 invalid_request`;
too few live replicas for an interval gets `503 insufficient_replicas`, and the same cursor
works again later. Pages are counted in `tidedb_requests_total{op="scan"}` and the requests to
replicas in `tidedb_replica_requests_total{kind="scan"}`.

## Health checks

| Endpoint | Returns `200` when | Use it for |
|---|---|---|
| `GET /health/live` | the process is running | liveness probe: restart the process if this fails |
| `GET /health/ready` | storage has recovered and the node has joined the cluster | readiness probe: send traffic only when this passes |

While a node replays its write-ahead log after a crash, `live` is `200` and `ready` is `503`.
Client requests in that window get `503 unavailable`.

With `--tls client` or `all` the endpoints are served over HTTPS only, like the rest of the
client API; probes must use HTTPS (in Kubernetes, `scheme: HTTPS`, which the chart sets).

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

3. The node hands its data over, marks itself `left` and exits with code 0. The hand-over runs
   in the node, not in the request: if the client disconnects (a timeout, a dropped `kubectl
   exec`), the node still finishes, and sending the request again waits for the running
   decommission and returns its result.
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
