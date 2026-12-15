## ADDED Requirements

### Requirement: TLS in the chart
With `tls.enabled=true` the chart SHALL run every node with `--tls all`, using the Secret named
by `tls.existingSecret` or a CA and certificate it generates once and keeps across upgrades. The
probes, the `helm test` pod, the CLI inside the pods and the ServiceMonitor SHALL use HTTPS.

#### Scenario: Chart renders TLS
- **WHEN** the chart is rendered with `tls.enabled=true` and the ServiceMonitor enabled
- **THEN** the output has a Secret with `tls.crt`, `tls.key` and `ca.crt`, `TIDEDB_TLS=all`, HTTPS probes, and an HTTPS ServiceMonitor with the CA

#### Scenario: Existing Secret used
- **WHEN** the chart is rendered with `tls.enabled=true` and `tls.existingSecret=my-tls`
- **THEN** no Secret is generated and the pods mount `my-tls`

#### Scenario: TLS cluster on kind
- **WHEN** `scripts/k8s-e2e.sh --tls` runs in the test VM
- **THEN** every step passes over HTTPS, including the pod deletion under writes, the rolling restart, scaling in with decommission and the metrics scrape, and the generated Secret is unchanged by the upgrades
