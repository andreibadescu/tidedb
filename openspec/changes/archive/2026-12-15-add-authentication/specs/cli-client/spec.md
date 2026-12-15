## ADDED Requirements

### Requirement: Tokens in the CLI
The CLI SHALL send the token from `TIDEDB_TOKEN`, or from the file named by `--token-file`
(`TIDEDB_TOKEN_FILE`), as `Authorization: Bearer` on every request, including the benchmark. It
SHALL refuse to run when both are set, and a `401` answer SHALL say how to give a token.

#### Scenario: CLI with a token
- **WHEN** `TIDEDB_TOKEN=TOKEN tidedb put k v` and `tidedb --token-file FILE get k` run against a node whose token file has that token with the `write` role
- **THEN** both exit 0 and the get prints `v`, and without a token the command exits 1 with `unauthorized` and a hint naming `TIDEDB_TOKEN`

### Requirement: Token creation
`tidedb token create --name NAME --role ROLE --out FILE` SHALL write a new token with 256 random
bits to FILE with mode 0600, refuse to overwrite an existing FILE, and print the token file line
`NAME ROLE sha256:HEX` for it on stdout without printing the token.

#### Scenario: Token for a node
- **WHEN** a token is created with `tidedb token create`, its printed line is used as a node's token file, and the CLI is run with `--token-file FILE`
- **THEN** the node accepts the token with the given role, FILE has mode 0600, stdout does not contain the token, and repeating the command exits 1 without changing FILE

### Requirement: Metrics from the CLI
`tidedb metrics` SHALL print the node's `/metrics` output, sending the token like every other
command.

#### Scenario: CLI prints metrics
- **WHEN** `tidedb metrics` runs with a `monitor` token against a node with a token file
- **THEN** it exits 0 and prints the exposition, including `tidedb_ready`

### Requirement: Certificate validity bounds
`tidedb certs ca` and `tidedb certs node` SHALL accept `--days` from 1 to 36500 and SHALL refuse
any other value with exit code 1 without writing a file.

#### Scenario: Validity out of range refused
- **WHEN** `tidedb certs ca --days 0` or `--days 36501` runs, or `tidedb certs node` with `--days 0`
- **THEN** it exits 1 naming the allowed range and writes no file, while `--days 1` and `--days 36500` succeed
