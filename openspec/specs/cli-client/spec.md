# cli-client Specification

## Purpose

The `tidedb` command-line tool lets people use and operate a TideDB cluster from a terminal: read and write data, inspect cluster health, run maintenance and measure performance.

## Requirements

### Requirement: Target node selection
The CLI SHALL send requests to the node address given by `--node` or the `TIDEDB_NODE` environment variable. The default is `http://127.0.0.1:7070`. If the node cannot be reached, the CLI SHALL print a clear error and exit with a non-zero code.

#### Scenario: Node unreachable
- **WHEN** a user runs `tidedb get k` and no node listens at the target address
- **THEN** the CLI prints an error that names the address and exits with code 1

### Requirement: Data commands
The CLI SHALL provide these commands:
- `put <key> <value>`, also reading the value from stdin when the value is `-`
- `get <key>`, which prints the raw value to stdout
- `delete <key>`

Each command SHALL accept `--consistency` with any level the API accepts, including `local_quorum`. A missing key SHALL make `get` exit with code 2. Other errors SHALL exit with code 1.

#### Scenario: Round trip
- **WHEN** a user runs `tidedb put greeting hello` and then `tidedb get greeting`
- **THEN** the second command prints `hello` and exits with code 0

#### Scenario: Missing key
- **WHEN** a user runs `tidedb get nothing-here`
- **THEN** the CLI prints a not-found message to stderr and exits with code 2

#### Scenario: Local quorum from the CLI
- **WHEN** a user runs `tidedb put`, `get` and `delete` with `--consistency local_quorum` against a three-node cluster
- **THEN** each command succeeds

### Requirement: Cluster commands
The CLI SHALL provide:
- `cluster status`, which shows the replication setting and the members, their region, zone, status and ring share in a table, or as JSON with `--json`
- `cluster repair`, `cluster cleanup` and `cluster decommission`, which run against the target node
- `cluster remove <node-id>`
- `cluster snapshot --to DEST`, which backs up every node (see the backups specification)

and `restore --from SRC`, which loads a backup into the target node's cluster.

#### Scenario: Status table
- **WHEN** a user runs `tidedb cluster status` against a healthy three-node cluster
- **THEN** the CLI prints a table with one row per node, showing node ID, address, region, zone, status and ring share

#### Scenario: Status table with zones
- **WHEN** a user runs `tidedb cluster status` against a cluster whose nodes run in zones `a`, `b` and `c`
- **THEN** the `ZONE` column shows each node's zone

#### Scenario: Status table with regions
- **WHEN** a user runs `tidedb cluster status` against a cluster with nodes in regions `eu` and `us` and replication factor `eu=2,us=1`
- **THEN** the header shows `replication factor eu=2,us=1` and the `REGION` column shows each node's region

### Requirement: Benchmark command
`tidedb bench` SHALL run a configurable load (number of operations, concurrency, value size, read/write ratio, consistency level) against one or more nodes. It SHALL report throughput, latency percentiles (p50, p95, p99) and the error count.

#### Scenario: Write benchmark
- **WHEN** a user runs `tidedb bench --ops 10000 --concurrency 32 --write-ratio 1.0`
- **THEN** the CLI performs 10,000 writes and prints operations per second, p50/p95/p99 latency and the number of errors

### Requirement: Health command
`tidedb health` SHALL check the target node's readiness probe. It SHALL print `ready` and exit 0 when the node is ready, and print `not ready` (or the connection error) and exit 1 otherwise.

#### Scenario: Ready node
- **WHEN** a user runs `tidedb health` against a ready node
- **THEN** the CLI prints `ready` and exits with code 0

#### Scenario: Node not reachable
- **WHEN** a user runs `tidedb health` against an address where no node listens
- **THEN** the CLI exits with code 1

### Requirement: HTTPS nodes and private CAs
The CLI SHALL talk to `https://` node addresses, verifying the server certificate against the
system's roots plus the CA given with `--ca-cert` (`TIDEDB_CA_CERT`). An address without a
scheme SHALL keep meaning plain HTTP.

#### Scenario: CLI with a private CA
- **WHEN** `tidedb --node https://127.0.0.1:PORT --ca-cert ca.crt put k v` and `get k` run against a node with `--tls client`
- **THEN** both succeed, and without `--ca-cert` the command exits 1 with a certificate error

### Requirement: Certificate generation
`tidedb certs ca --out DIR` SHALL create a CA (`ca.crt`, `ca.key`), and `tidedb certs node --ca DIR
--out DIR --name NAME --host H...` SHALL create `NAME.crt` and `NAME.key` signed by it, valid for
server and client authentication, naming every `--host` plus `localhost` and `127.0.0.1`.
Private keys SHALL be written with mode 0600 and existing files SHALL NOT be overwritten.

#### Scenario: Certificates for a cluster
- **WHEN** a CA and node certificates are created with `tidedb certs` and used to start nodes with `--tls all`
- **THEN** the nodes form a cluster, the key files have mode 0600, and repeating a command refuses to overwrite its files

### Requirement: Tokens in the CLI
The CLI SHALL send the token from `TIDEDB_TOKEN`, or from the file named by `--token-file`
(`TIDEDB_TOKEN_FILE`), as `Authorization: Bearer` on every request, including the benchmark. It
SHALL refuse to run when both are set, and a `401` answer SHALL say how to give a token. An empty
or whitespace-only `TIDEDB_TOKEN` SHALL count as unset. The CLI SHALL print a warning on stderr,
and continue, when the token file can be read by other users, or by its group unless the file is
owned by root.

#### Scenario: CLI with a token
- **WHEN** `TIDEDB_TOKEN=TOKEN tidedb put k v` and `tidedb --token-file FILE get k` run against a node whose token file has that token with the `write` role
- **THEN** both exit 0 and the get prints `v`, and without a token the command exits 1 with `unauthorized` and a hint naming `TIDEDB_TOKEN`

#### Scenario: Token file other users can read
- **WHEN** the CLI runs with a token file of mode 0644, and then with the same file at mode 0600
- **THEN** both commands succeed; the first prints a warning naming the file, its mode and `chmod 600`, the second prints none

#### Scenario: Empty TIDEDB_TOKEN counts as unset
- **WHEN** the CLI runs with `TIDEDB_TOKEN` empty or only spaces, once with `--token-file FILE` and once without
- **THEN** the first sends the file's token and succeeds without a "not both" error, and the second is refused with `unauthorized` and the hint naming `TIDEDB_TOKEN`

### Requirement: Token creation
`tidedb token create --name NAME --role ROLE --out FILE` SHALL write a new token with 256 random
bits to FILE with mode 0600, refuse to overwrite an existing FILE, and print the token file line
`NAME ROLE sha256:HEX` for it on stdout without printing the token.

#### Scenario: Token for a node
- **WHEN** a token is created with `tidedb token create`, its printed line is used as a node's token file, and the CLI is run with `--token-file FILE`
- **THEN** the node accepts the token with the given role, FILE has mode 0600, stdout does not contain the token, and repeating the command exits 1 without changing FILE

### Requirement: Metrics from the CLI
`tidedb metrics` SHALL print the node's `/metrics` output, sending the token like every other
command.

#### Scenario: CLI prints metrics
- **WHEN** `tidedb metrics` runs with a `monitor` token against a node with a token file
- **THEN** it exits 0 and prints the exposition, including `tidedb_ready`

### Requirement: Certificate validity bounds
`tidedb certs ca` and `tidedb certs node` SHALL accept `--days` from 1 to 36500 and SHALL refuse
any other value with exit code 1 without writing a file.

#### Scenario: Validity out of range refused
- **WHEN** `tidedb certs ca --days 0` or `--days 36501` runs, or `tidedb certs node` with `--days 0`
- **THEN** it exits 1 naming the allowed range and writes no file, while `--days 1` and `--days 36500` succeed

### Requirement: Scan command
The CLI SHALL provide `scan [--keys-only] [--limit N] [--cursor C] [--consistency CL]`, which
follows the API's cursor until the end of the ring and prints each record as one JSON line as
the API returns it, or each key on its own line with `--keys-only`. When a page fails, it SHALL
print the error and the cursor to resume from to stderr and exit with code 1.

#### Scenario: Export every key
- **WHEN** a user runs `tidedb scan --limit 7` against a cluster holding 100 keys of which 10 were deleted
- **THEN** it prints 90 JSON lines whose keys, values and timestamps match the cluster, and exits with code 0; with `--keys-only` it prints the same 90 keys, one per line

#### Scenario: Resume a failed scan
- **WHEN** a scan at `all` fails because a node is down
- **THEN** the CLI prints `resume with --cursor` and a cursor and exits with code 1, and running it again with that cursor once the node is back prints the remaining keys
