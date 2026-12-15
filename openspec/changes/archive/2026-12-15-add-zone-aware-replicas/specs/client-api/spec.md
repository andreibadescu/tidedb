## MODIFIED Requirements

### Requirement: Cluster status
`GET /v1/cluster` SHALL return JSON that includes:
- the cluster name and replication factor
- for each member: node ID, address, zone (empty without one), status (`up`, `down`, `left`), number of ring positions and share of the ring

#### Scenario: Inspect a three-node cluster
- **WHEN** an operator requests `GET /v1/cluster` from any node of a healthy three-node cluster
- **THEN** the response lists three members with status `up` whose ring shares add up to 100%

#### Scenario: Status shows zones
- **WHEN** an operator requests `GET /v1/cluster` from a cluster whose nodes run in zones `a`, `b` and `c`
- **THEN** each member has `zone` set to its node's zone
