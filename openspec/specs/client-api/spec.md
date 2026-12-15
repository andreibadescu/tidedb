# client-api Specification

## Purpose

The public HTTP interface that applications, operators and the CLI use to read and write data, inspect the cluster, run maintenance and check node health.

## Requirements

### Requirement: Put a value
`PUT /v1/kv/{key}` SHALL store the raw request body as the value of the URL-decoded key. It SHALL take an optional `consistency` query parameter (`one`, `quorum`, `all`, `local_quorum`). On success it SHALL return `200` with JSON holding the key, the write timestamp and the number of replicas that acknowledged.

#### Scenario: Successful put
- **WHEN** a client sends `PUT /v1/kv/user%3A1` with body `alice`
- **THEN** the response is `200` with JSON `{"key":"user:1","timestamp":"<hlc>","acks":<n>}`

### Requirement: Get a value
`GET /v1/kv/{key}` SHALL return `200` with the raw value as an `application/octet-stream` body and the timestamp in the `X-TideDB-Timestamp` header. It SHALL return `404` if the key does not exist or is deleted. It SHALL take the same `consistency` parameter.

#### Scenario: Existing key
- **WHEN** a client gets a key that holds `alice`
- **THEN** the response is `200` with body `alice` and an `X-TideDB-Timestamp` header

#### Scenario: Missing key
- **WHEN** a client gets a key that was never written
- **THEN** the response is `404` with a JSON error with code `not_found`

### Requirement: Delete a value
`DELETE /v1/kv/{key}` SHALL delete the key at the given consistency level and return `200` with JSON holding the key and the delete timestamp. Deleting a missing key SHALL also succeed.

#### Scenario: Delete then get
- **WHEN** a client deletes a key and then gets it
- **THEN** the delete returns `200` and the get returns `404`

### Requirement: Consistent error responses
Every error SHALL return JSON `{"error":{"code":"...","message":"..."}}` with a matching status:
- `400 invalid_request`
- `404 not_found`
- `413 too_large`
- `503 insufficient_replicas`
- `504 timeout`
- `503 unavailable` (the node is starting up or shutting down)
- `500 internal`

#### Scenario: Invalid consistency level
- **WHEN** a client sends `consistency=two`
- **THEN** the response is `400` with code `invalid_request` and a message that lists the allowed values

#### Scenario: Not enough replicas
- **WHEN** a write at `all` cannot reach every replica
- **THEN** the response is `503` with code `insufficient_replicas`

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

### Requirement: Admin operations
The API SHALL provide these operations under `/v1/admin`:
- `POST /v1/admin/repair` starts a repair.
- `POST /v1/admin/cleanup` starts a cleanup.
- `POST /v1/admin/decommission` makes the receiving node leave the cluster.
- `POST /v1/admin/remove/{node_id}` removes a dead member.
- `/v1/admin/snapshots` and `/v1/admin/load` handle backups (backups specification).

Repair, cleanup, decommission and remove SHALL return `202` and a JSON result or status.

#### Scenario: Remove a live node
- **WHEN** an operator tries to remove a member that is `up`
- **THEN** the response is `400` with code `invalid_request`, explaining that live nodes must be decommissioned instead

### Requirement: Health probes
`GET /health/live` SHALL return `200` while the process is running. `GET /health/ready` SHALL return `200` only once storage has recovered and the node has joined the cluster, and `503` before that and during shutdown.

#### Scenario: Readiness during startup
- **WHEN** a node is still replaying its write-ahead log
- **THEN** `/health/live` returns `200` and `/health/ready` returns `503`
