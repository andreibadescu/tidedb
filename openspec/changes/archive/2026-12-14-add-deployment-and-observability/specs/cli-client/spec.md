# Spec Delta

## ADDED Requirements

### Requirement: Health command
`tidedb health` SHALL check the target node's readiness probe. It SHALL print `ready` and exit 0 when the node is ready, and print `not ready` (or the connection error) and exit 1 otherwise.

#### Scenario: Ready node
- **WHEN** a user runs `tidedb health` against a ready node
- **THEN** the CLI prints `ready` and exits with code 0

#### Scenario: Node not reachable
- **WHEN** a user runs `tidedb health` against an address where no node listens
- **THEN** the CLI exits with code 1
