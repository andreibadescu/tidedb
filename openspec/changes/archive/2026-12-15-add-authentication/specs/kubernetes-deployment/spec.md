## ADDED Requirements

### Requirement: Authentication in the chart
With `auth.enabled=true` the chart SHALL run every node with a token file from the Secret named
by `auth.existingSecret` or from a Secret it generates once, with an `admin` and a `monitor`
token, and keeps across upgrades. The Secret SHALL be mounted as a directory so that token
changes reach the nodes without a restart. The CLI inside the pods, `scripts/k8s-scale-down.sh`
and the `helm test` pod SHALL use the admin token, and the ServiceMonitor the monitor token.

#### Scenario: Chart renders authentication
- **WHEN** the chart is rendered with `auth.enabled=true` and the ServiceMonitor enabled
- **THEN** the output has a Secret with `tokens`, `admin-token` and `monitor-token` whose token file lists the hashes of both tokens, `TIDEDB_AUTH_TOKENS` and `TIDEDB_TOKEN_FILE` in the pods, the Secret mounted without `subPath`, the helm test pod with the admin token, and a ServiceMonitor with a bearer token from `monitor-token`

#### Scenario: Existing token Secret used
- **WHEN** the chart is rendered with `auth.enabled=true` and `auth.existingSecret=my-tokens`
- **THEN** no token Secret is generated, and the pods, the helm test pod and the ServiceMonitor use `my-tokens`

#### Scenario: Secure cluster on kind
- **WHEN** `scripts/k8s-e2e.sh --tls --auth` runs in the test VM
- **THEN** every step passes with tokens over HTTPS, a request without a token gets `401`, the monitor token cannot write, a token added to the Secret is accepted by every pod without a restart, and the generated Secrets are unchanged by the upgrades
