## MODIFIED Requirements

### Requirement: Cluster commands
The CLI SHALL provide:
- `cluster status`, which shows members, their status and their ring share in a table, or as JSON with `--json`
- `cluster repair`, `cluster cleanup` and `cluster decommission`, which run against the target node
- `cluster remove <node-id>`
- `cluster snapshot --to DEST`, which backs up every node (see the backups specification)

and `restore --from SRC`, which loads a backup into the target node's cluster.

#### Scenario: Status table
- **WHEN** a user runs `tidedb cluster status` against a healthy three-node cluster
- **THEN** the CLI prints a table with one row per node, showing node ID, address, status and ring share
