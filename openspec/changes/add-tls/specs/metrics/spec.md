## ADDED Requirements

### Requirement: TLS metrics
The metrics endpoint SHALL export `tidedb_tls_handshake_failures_total{api}`, a counter of failed
or timed-out TLS handshakes per API (`client` or `peer`), present with value 0 on a node that
serves TLS on that API.

#### Scenario: TLS metric exported
- **WHEN** `/metrics` is scraped from a node with `--tls all`
- **THEN** the output contains `tidedb_tls_handshake_failures_total` for `api="client"` and `api="peer"`
