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

Each command SHALL accept `--consistency`. A missing key SHALL make `get` exit with code 2. Other errors SHALL exit with code 1.

#### Scenario: Round trip
- **WHEN** a user runs `tidedb put greeting hello` and then `tidedb get greeting`
- **THEN** the second command prints `hello` and exits with code 0

#### Scenario: Missing key
- **WHEN** a user runs `tidedb get nothing-here`
- **THEN** the CLI prints a not-found message to stderr and exits with code 2

### Requirement: Cluster commands
The CLI SHALL provide:
- `cluster status`, which shows members, their status and their ring share in a table, or as JSON with `--json`
- `cluster repair`, `cluster cleanup` and `cluster decommission`, which run against the target node
- `cluster remove <node-id>`

#### Scenario: Status table
- **WHEN** a user runs `tidedb cluster status` against a healthy three-node cluster
- **THEN** the CLI prints a table with one row per node, showing node ID, address, status and ring share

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
