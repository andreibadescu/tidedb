# local-deployment Specification

## Purpose

Lets anyone start a complete TideKV environment on one machine with one command: a three-node cluster, Prometheus scraping it with alert rules loaded, and Grafana with the TideKV dashboard.

## Requirements

### Requirement: One-command local stack
`docker compose up` in `deploy/compose` SHALL start three TideKV nodes forming one cluster, Prometheus and Grafana. The nodes' client APIs SHALL be published on host ports 7070, 7080 and 7090, Prometheus on 9090 and Grafana on 3000. Data SHALL be kept in named volumes.

#### Scenario: Cluster forms
- **WHEN** an operator runs `docker compose up -d --wait` in `deploy/compose`
- **THEN** all three TideKV containers are healthy and `tidekv cluster status` against `127.0.0.1:7070` lists three members as `up`

### Requirement: Observability wired up
Prometheus SHALL scrape all three nodes and load the TideKV alert rules. Grafana SHALL start with Prometheus as a provisioned data source and the TideKV dashboard, viewable without logging in.

#### Scenario: Targets and dashboard
- **WHEN** the stack is running
- **THEN** Prometheus reports three TideKV targets with health `up` and the alert rules loaded, and Grafana's API returns the TideKV dashboard

### Requirement: Failure demo
Stopping one node container SHALL leave the cluster serving `quorum` reads and writes. Prometheus SHALL show that node's target as down.

#### Scenario: Stop a node
- **WHEN** an operator runs `docker compose stop tidekv-2` and writes a key at `quorum` through node 1
- **THEN** the write succeeds and Prometheus reports the `tidekv-2` target as down
