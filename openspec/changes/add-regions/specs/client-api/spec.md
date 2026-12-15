## MODIFIED Requirements

### Requirement: Put a value
`PUT /v1/kv/{key}` SHALL store the raw request body as the value of the URL-decoded key. It SHALL take an optional `consistency` query parameter (`one`, `quorum`, `all`, `local_quorum`). On success it SHALL return `200` with JSON holding the key, the write timestamp and the number of replicas that acknowledged.

#### Scenario: Successful put
- **WHEN** a client sends `PUT /v1/kv/user%3A1` with body `alice`
- **THEN** the response is `200` with JSON `{"key":"user:1","timestamp":"<hlc>","acks":<n>}`

### Requirement: Cluster status
`GET /v1/cluster` SHALL return JSON that includes:
- the cluster name, the replication factor (the largest number of copies any region holds) and the replication setting as given (`3`, or a list such as `eu=3,us=2`)
- for each member: node ID, address, zone and region (empty without one), status (`up`, `down`, `left`), number of ring positions and share of the ring

#### Scenario: Inspect a three-node cluster
- **WHEN** an operator requests `GET /v1/cluster` from any node of a healthy three-node cluster
- **THEN** the response lists three members with status `up` whose ring shares add up to 100%

#### Scenario: Status shows zones
- **WHEN** an operator requests `GET /v1/cluster` from a cluster whose nodes run in zones `a`, `b` and `c`
- **THEN** each member has `zone` set to its node's zone

#### Scenario: Status shows regions
- **WHEN** an operator requests `GET /v1/cluster` from a cluster with nodes in regions `eu` and `us` and replication factor `eu=2,us=1`
- **THEN** each member has `region` set to its node's region, `replication` is `eu=2,us=1` and `replication_factor` is 2
