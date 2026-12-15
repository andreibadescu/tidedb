## ADDED Requirements

### Requirement: Operator health checks in the chart
With `operator.enabled=true` the operator container SHALL listen for health checks on all
addresses on a `health` port, with a liveness probe on `/health/live` and a readiness probe on
`/health/ready`.

#### Scenario: Chart renders the operator probes
- **WHEN** the chart is rendered with `operator.enabled=true`, TLS and authentication
- **THEN** the operator container has the port `health` (8080), `TIDEDB_OPERATOR_HEALTH_LISTEN=0.0.0.0:8080`, a liveness probe on `/health/live` and a readiness probe on `/health/ready`, both on that port

#### Scenario: Operator ready on kind
- **WHEN** the secure kind test installs the chart with the operator and scales out and back in
- **THEN** the operator pod has both probes, is Ready, and has not restarted by the end of the test
