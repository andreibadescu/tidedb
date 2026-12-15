# metrics Specification

## Purpose

Exposes what each TideDB node is doing as Prometheus metrics, so operators can graph traffic, latency, errors, replication health and storage internals, and alert on problems.

## Requirements

### Requirement: Metrics endpoint
Every node SHALL serve `GET /metrics` on its client port in the Prometheus text exposition format (version 0.0.4), with a `# HELP` and `# TYPE` line for every metric family. Metric names SHALL start with `tidedb_`. The endpoint SHALL answer even while the node is starting up.

#### Scenario: Scrape a running node
- **WHEN** Prometheus or `curl` requests `/metrics` from a node
- **THEN** the response is `200` with content type `text/plain; version=0.0.4` and every sample line belongs to a family declared with `# HELP` and `# TYPE`

#### Scenario: Scrape during startup
- **WHEN** `/metrics` is requested while the node is still recovering storage
- **THEN** the response is `200` and `tidedb_ready` is `0`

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

### Requirement: Cluster and node metrics
Each node SHALL expose:
- `tidedb_cluster_members{status}`: the number of members it sees in each status, including `down`
- `tidedb_ring_share_ratio`: its primary share of the ring, 0 to 1
- `tidedb_ready`: 0 or 1
- `tidedb_node_info{node_id,cluster,version}` with the value 1
- `tidedb_process_start_time_seconds`

#### Scenario: A down peer is visible
- **WHEN** one node of a three-node cluster is killed
- **THEN** within the failure timeout the other nodes report `tidedb_cluster_members{status="down"} 1` and `tidedb_cluster_members{status="up"} 2`

### Requirement: Storage metrics
Each node SHALL expose its storage engine state:
- the gauges `tidedb_storage_sstables`, `tidedb_storage_memtable_bytes` and `tidedb_storage_disk_bytes`
- the counters `tidedb_storage_flushes_total`, `tidedb_storage_compactions_total`, `tidedb_storage_bloom_skips_total`, `tidedb_storage_sstable_reads_total` and `tidedb_storage_tombstones_purged_total`

#### Scenario: Flushes are counted
- **WHEN** enough data is written to a node to flush its memtable twice
- **THEN** `tidedb_storage_flushes_total` is at least 2 and `tidedb_storage_disk_bytes` is greater than 0

### Requirement: TLS metrics
The metrics endpoint SHALL export `tidedb_tls_handshake_failures_total{api}`, a counter of failed
or timed-out TLS handshakes per API (`client` or `peer`), present with value 0 on a node that
serves TLS on that API.

#### Scenario: TLS metric exported
- **WHEN** `/metrics` is scraped from a node with `--tls all`
- **THEN** the output contains `tidedb_tls_handshake_failures_total` for `api="client"` and `api="peer"`

### Requirement: Authentication metrics
A node with a token file SHALL export `tidedb_auth_failures_total{reason}`, a counter of refused
client requests with `reason` `missing`, `invalid` or `forbidden` (each present with value 0 from
startup), and `tidedb_auth_token_file_valid`, a gauge that is 1 while the latest content of the
token file is in use and 0 while a changed file that could not be loaded is being ignored. A node
without a token file SHALL NOT export them.

#### Scenario: Authentication metrics exported
- **WHEN** a node with a token file refuses a request without a token, one with an unknown token and one with too low a role, and `/metrics` is then scraped with a `monitor` token
- **THEN** each of the three reasons shows 1 and `tidedb_auth_token_file_valid` is 1, and it becomes 0 after the file is replaced by an invalid one
