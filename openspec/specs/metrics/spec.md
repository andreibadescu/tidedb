# metrics Specification

## Purpose

Exposes what each TideKV node is doing as Prometheus metrics, so operators can graph traffic, latency, errors, replication health and storage internals, and alert on problems.

## Requirements

### Requirement: Metrics endpoint
Every node SHALL serve `GET /metrics` on its client port in the Prometheus text exposition format (version 0.0.4), with a `# HELP` and `# TYPE` line for every metric family. Metric names SHALL start with `tidekv_`. The endpoint SHALL answer even while the node is starting up.

#### Scenario: Scrape a running node
- **WHEN** Prometheus or `curl` requests `/metrics` from a node
- **THEN** the response is `200` with content type `text/plain; version=0.0.4` and every sample line belongs to a family declared with `# HELP` and `# TYPE`

#### Scenario: Scrape during startup
- **WHEN** `/metrics` is requested while the node is still recovering storage
- **THEN** the response is `200` and `tidekv_ready` is `0`

### Requirement: Request metrics
Each node SHALL count the client requests it coordinates in `tidekv_requests_total{op,status}` and record their latency in the histogram `tidekv_request_duration_seconds{op}`. `op` is `put`, `get` or `delete`. `status` is `ok` or the API error code (for example `not_found` or `insufficient_replicas`).

#### Scenario: Requests are counted by outcome
- **WHEN** a client makes 3 successful puts and 1 get of a missing key through a node
- **THEN** that node's `tidekv_requests_total{op="put",status="ok"}` has grown by 3, `{op="get",status="not_found"}` by 1, and the `put` latency histogram count by 3

### Requirement: Replication and healing metrics
Each node SHALL expose:
- `tidekv_replica_requests_total{kind,result}` (`kind` is `write` or `read`, `result` is `ok` or `error`)
- `tidekv_hints_stored_total`, `tidekv_hints_delivered_total` and `tidekv_hints_dropped_total`
- the gauge `tidekv_hints_pending`
- `tidekv_read_repairs_total`, `tidekv_repair_ranges_compared_total` and `tidekv_repair_records_transferred_total`
- `tidekv_gossip_rounds_total` and `tidekv_clock_drift_warnings_total`

#### Scenario: Hints are visible while a replica is down
- **WHEN** a replica is down and a write is acknowledged at `quorum`
- **THEN** the coordinator's `tidekv_hints_stored_total` and `tidekv_hints_pending` increase, and after the replica returns `tidekv_hints_delivered_total` increases and `tidekv_hints_pending` returns to 0

### Requirement: Cluster and node metrics
Each node SHALL expose:
- `tidekv_cluster_members{status}`: the number of members it sees in each status, including `down`
- `tidekv_ring_share_ratio`: its primary share of the ring, 0 to 1
- `tidekv_ready`: 0 or 1
- `tidekv_node_info{node_id,cluster,version}` with the value 1
- `tidekv_process_start_time_seconds`

#### Scenario: A down peer is visible
- **WHEN** one node of a three-node cluster is killed
- **THEN** within the failure timeout the other nodes report `tidekv_cluster_members{status="down"} 1` and `tidekv_cluster_members{status="up"} 2`

### Requirement: Storage metrics
Each node SHALL expose its storage engine state:
- the gauges `tidekv_storage_sstables`, `tidekv_storage_memtable_bytes` and `tidekv_storage_disk_bytes`
- the counters `tidekv_storage_flushes_total`, `tidekv_storage_compactions_total`, `tidekv_storage_bloom_skips_total`, `tidekv_storage_sstable_reads_total` and `tidekv_storage_tombstones_purged_total`

#### Scenario: Flushes are counted
- **WHEN** enough data is written to a node to flush its memtable twice
- **THEN** `tidekv_storage_flushes_total` is at least 2 and `tidekv_storage_disk_bytes` is greater than 0
