## ADDED Requirements

### Requirement: Health check follows the node address setting
The image's health check SHALL run `tidedb health` against `TIDEDB_NODE`, which defaults to
`127.0.0.1:7070` in the image, so it also works when the client API uses TLS and `TIDEDB_NODE`
and `TIDEDB_CA_CERT` point at it.

#### Scenario: Healthy with TLS
- **WHEN** the image runs with `TIDEDB_TLS=client`, a mounted certificate, `TIDEDB_NODE=https://localhost:7070` and `TIDEDB_CA_CERT`
- **THEN** `docker inspect` reports the container as `healthy`
