## ADDED Requirements

### Requirement: Authentication metrics
A node with a token file SHALL export `tidedb_auth_failures_total{reason}`, a counter of refused
client requests with `reason` `missing`, `invalid` or `forbidden` (each present with value 0 from
startup), and `tidedb_auth_token_file_valid`, a gauge that is 1 while the latest content of the
token file is in use and 0 while a changed file that could not be loaded is being ignored. A node
without a token file SHALL NOT export them.

#### Scenario: Authentication metrics exported
- **WHEN** a node with a token file refuses a request without a token, one with an unknown token and one with too low a role, and `/metrics` is then scraped with a `monitor` token
- **THEN** each of the three reasons shows 1 and `tidedb_auth_token_file_valid` is 1, and it becomes 0 after the file is replaced by an invalid one
