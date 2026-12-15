## MODIFIED Requirements

### Requirement: Roles
Roles SHALL be ordered, each allowing everything the previous one allows: `monitor` (`GET
/metrics`, `GET /v1/cluster`), `read` (plus `GET /v1/kv/{key}` and `GET /v1/scan`), `write`
(plus `PUT` and `DELETE /v1/kv/{key}`) and `admin` (plus `POST /v1/admin/...`). Any other path
SHALL need a token of any role. A known token with too low a role SHALL get `403` with code
`forbidden` and a message naming the role needed.

#### Scenario: Roles limit what a token can do
- **WHEN** tokens with each role get, put and delete a key, scan, request cluster status and metrics, and start a repair
- **THEN** each request succeeds exactly when the role allows it, and otherwise gets `403` with code `forbidden` naming the role needed
