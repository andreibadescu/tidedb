# node-runtime Specification

## Purpose

Defines how a TideDB node process is configured, started, observed through its logs and stopped. Operators can run it the same way on a laptop, a VM or, later, a container platform.

## Requirements

### Requirement: Configuration from flags and environment
Every setting of `tidedb-server` SHALL be settable by a command-line flag and by a `TIDEDB_`-prefixed environment variable. Flags take precedence. The settings include node address, advertised address, data directory, cluster name, seeds, replication factor, virtual nodes and timeouts. Every setting SHALL have a documented default.

#### Scenario: Environment configuration
- **WHEN** a node is started with `TIDEDB_LISTEN=0.0.0.0:7071` and no `--listen` flag
- **THEN** the node listens on port 7071

#### Scenario: Flag overrides environment
- **WHEN** both `TIDEDB_LISTEN=0.0.0.0:7071` and `--listen 0.0.0.0:7072` are given
- **THEN** the node listens on port 7072

### Requirement: Invalid configuration fails fast
The node SHALL check its configuration at startup. If the configuration is invalid, it SHALL exit with a non-zero code and a message that names the setting.

#### Scenario: Bad replication factor
- **WHEN** a node is started with `--replication-factor 0`
- **THEN** it exits with a non-zero code and a message naming `replication-factor`

### Requirement: Structured logs
The node SHALL write logs to stdout in human-readable format by default and in JSON lines with `--log-format json`. The level is set with `--log-level` or `RUST_LOG`. Each log line SHALL include a timestamp, level, node ID and message. Startup, membership changes, flushes, compactions, repairs and errors SHALL be logged.

#### Scenario: JSON logs
- **WHEN** a node is started with `--log-format json`
- **THEN** every line on stdout is a valid JSON object with `timestamp`, `level`, `node_id` and `message` fields

### Requirement: Graceful shutdown
On SIGTERM or SIGINT the node SHALL do the following, in order:
1. Mark itself not ready.
2. Stop accepting new client requests.
3. Finish in-flight requests, waiting at most a configurable time (default 10 seconds).
4. Flush in-memory data to disk.
5. Exit with code 0.

#### Scenario: SIGTERM during traffic
- **WHEN** a node receives SIGTERM while clients are writing to it
- **THEN** every write it acknowledged is readable after restart, and the process exits with code 0 within the drain timeout plus flush time
