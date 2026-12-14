# Spec Delta

## ADDED Requirements

### Requirement: Decommissioned node stays idle
A decommissioned node that is started again with the same data directory SHALL NOT try to rejoin the cluster. It SHALL keep running with `/health/live` returning `200` and `/health/ready` returning `503`, and log that it was decommissioned. This prevents a crash loop under supervisors that restart it, such as Kubernetes before the pod is removed.

#### Scenario: Decommissioned node restarted
- **WHEN** a decommissioned node is started again with the same data directory
- **THEN** it does not rejoin, `/health/live` returns `200`, `/health/ready` returns `503`, and the other nodes still see it as `left`
