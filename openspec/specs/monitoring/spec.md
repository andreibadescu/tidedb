# monitoring Specification

## Purpose

Ships ready-made monitoring for TideDB as code: a Grafana dashboard and Prometheus alert rules with runbooks, so operators know what to watch and what to do when an alert fires.

## Requirements

### Requirement: Grafana dashboard
The repository SHALL contain a Grafana dashboard (JSON) for TideDB, with panels for:
- request rate and error rate by operation
- latency percentiles (p50, p99)
- cluster members by status
- hints pending
- read repairs and records moved by repair
- replica errors
- storage (SSTables, memtable, disk)

Every panel's query SHALL use only metrics the nodes export.

#### Scenario: Queries reference real metrics
- **WHEN** the dashboard's queries are checked against a node's `/metrics` output
- **THEN** every metric name used in a query is exported by the node

### Requirement: Alert rules
The repository SHALL contain Prometheus alert rules that pass `promtool check rules`, for:
- a scrape target down
- a member seen as down
- a high error rate
- high p99 latency
- a growing hint backlog
- clock drift warnings

Each alert SHALL have a severity label, a summary and a link to its runbook section in `docs/deployment.md`.

#### Scenario: Rules are valid
- **WHEN** `promtool check rules` runs on the rules file
- **THEN** it reports success, and every alert has `severity`, `summary` and `runbook_url`

#### Scenario: Node down alert fires
- **WHEN** a node of the local stack is stopped for longer than the alert's `for` duration
- **THEN** Prometheus shows the `TideDBNodeDown` alert as firing for that node
