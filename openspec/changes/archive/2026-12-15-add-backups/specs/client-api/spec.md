## MODIFIED Requirements

### Requirement: Admin operations
The API SHALL provide these operations under `/v1/admin`:
- `POST /v1/admin/repair` starts a repair.
- `POST /v1/admin/cleanup` starts a cleanup.
- `POST /v1/admin/decommission` makes the receiving node leave the cluster.
- `POST /v1/admin/remove/{node_id}` removes a dead member.
- `/v1/admin/snapshots` and `/v1/admin/load` handle backups (backups specification).

Repair, cleanup, decommission and remove SHALL return `202` and a JSON result or status.

#### Scenario: Remove a live node
- **WHEN** an operator tries to remove a member that is `up`
- **THEN** the response is `400` with code `invalid_request`, explaining that live nodes must be decommissioned instead
