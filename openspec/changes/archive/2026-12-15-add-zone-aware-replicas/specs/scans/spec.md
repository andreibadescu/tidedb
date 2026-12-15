## MODIFIED Requirements

### Requirement: Scan page limits
A page SHALL hold at most `limit` records (1 to 10,000, default 1,000) and about 4 MiB of
values; a single record larger than that SHALL be returned alone in its page, so a page exceeds
4 MiB by at most one record. A cursor that is not 16 lowercase hex digits, optionally followed
by a dot and an even number of lowercase hex digits (at most 2,048), or a limit outside 1 to
10,000, SHALL get `400` with code `invalid_request`.

#### Scenario: Invalid scan parameters
- **WHEN** a client scans with a malformed cursor, `limit=0`, `limit=10001` or an unknown consistency level
- **THEN** each request gets `400` with code `invalid_request`
