## MODIFIED Requirements

### Requirement: Tokens in the CLI
The CLI SHALL send the token from `TIDEDB_TOKEN`, or from the file named by `--token-file`
(`TIDEDB_TOKEN_FILE`), as `Authorization: Bearer` on every request, including the benchmark. It
SHALL refuse to run when both are set, and a `401` answer SHALL say how to give a token. An empty
or whitespace-only `TIDEDB_TOKEN` SHALL count as unset. The CLI SHALL print a warning on stderr,
and continue, when the token file can be read by other users, or by its group unless the file is
owned by root.

#### Scenario: CLI with a token
- **WHEN** `TIDEDB_TOKEN=TOKEN tidedb put k v` and `tidedb --token-file FILE get k` run against a node whose token file has that token with the `write` role
- **THEN** both exit 0 and the get prints `v`, and without a token the command exits 1 with `unauthorized` and a hint naming `TIDEDB_TOKEN`

#### Scenario: Token file other users can read
- **WHEN** the CLI runs with a token file of mode 0644, and then with the same file at mode 0600
- **THEN** both commands succeed; the first prints a warning naming the file, its mode and `chmod 600`, the second prints none

#### Scenario: Empty TIDEDB_TOKEN counts as unset
- **WHEN** the CLI runs with `TIDEDB_TOKEN` empty or only spaces, once with `--token-file FILE` and once without
- **THEN** the first sends the file's token and succeeds without a "not both" error, and the second is refused with `unauthorized` and the hint naming `TIDEDB_TOKEN`
