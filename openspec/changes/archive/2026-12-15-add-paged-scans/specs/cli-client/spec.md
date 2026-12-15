## ADDED Requirements

### Requirement: Scan command
The CLI SHALL provide `scan [--keys-only] [--limit N] [--cursor C] [--consistency CL]`, which
follows the API's cursor until the end of the ring and prints each record as one JSON line as
the API returns it, or each key on its own line with `--keys-only`. When a page fails, it SHALL
print the error and the cursor to resume from to stderr and exit with code 1.

#### Scenario: Export every key
- **WHEN** a user runs `tidedb scan --limit 7` against a cluster holding 100 keys of which 10 were deleted
- **THEN** it prints 90 JSON lines whose keys, values and timestamps match the cluster, and exits with code 0; with `--keys-only` it prints the same 90 keys, one per line

#### Scenario: Resume a failed scan
- **WHEN** a scan at `all` fails because a node is down
- **THEN** the CLI prints `resume with --cursor` and a cursor and exits with code 1, and running it again with that cursor once the node is back prints the remaining keys
