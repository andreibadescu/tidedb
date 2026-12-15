## MODIFIED Requirements

### Requirement: Request metrics
Each node SHALL count the client requests it coordinates in `tidedb_requests_total{op,status}` and record their latency in the histogram `tidedb_request_duration_seconds{op}`. `op` is `put`, `get`, `delete` or `scan` (one scan page). `status` is `ok` or the API error code (for example `not_found` or `insufficient_replicas`).

#### Scenario: Requests are counted by outcome
- **WHEN** a client makes 3 successful puts and 1 get of a missing key through a node
- **THEN** that node's `tidedb_requests_total{op="put",status="ok"}` has grown by 3, `{op="get",status="not_found"}` by 1, and the `put` latency histogram count by 3

#### Scenario: Scan pages are counted
- **WHEN** a client requests 3 scan pages through a node of a three-node cluster, one of them with an invalid cursor
- **THEN** that node's `tidedb_requests_total{op="scan",status="ok"}` has grown by 2 and `{op="scan",status="invalid_request"}` by 1, the `scan` latency histogram count by 3, and `tidedb_replica_requests_total{kind="scan",result="ok"}` has grown

### Requirement: Replication and healing metrics
Each node SHALL expose:
- `tidedb_replica_requests_total{kind,result}` (`kind` is `write`, `read` or `scan`, `result` is `ok` or `error`)
- `tidedb_hints_stored_total`, `tidedb_hints_delivered_total` and `tidedb_hints_dropped_total`
- the gauge `tidedb_hints_pending`
- `tidedb_read_repairs_total`, `tidedb_repair_ranges_compared_total` and `tidedb_repair_records_transferred_total`
- `tidedb_gossip_rounds_total` and `tidedb_clock_drift_warnings_total`

#### Scenario: Hints are visible while a replica is down
- **WHEN** a replica is down and a write is acknowledged at `quorum`
- **THEN** the coordinator's `tidedb_hints_stored_total` and `tidedb_hints_pending` increase, and after the replica returns `tidedb_hints_delivered_total` increases and `tidedb_hints_pending` returns to 0
