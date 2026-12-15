## MODIFIED Requirements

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
