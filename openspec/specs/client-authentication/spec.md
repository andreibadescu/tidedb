# client-authentication Specification

## Purpose

Lets only clients holding a token use a node's client API, and limits each token to what its
role allows (monitor, read, write or admin).

## Requirements

### Requirement: Token file
A node SHALL accept `--auth-tokens FILE` (`TIDEDB_AUTH_TOKENS`); without it the client API SHALL
stay open, as before. The file SHALL list one token per line as `NAME ROLE sha256:HEX`, HEX being
the token's SHA-256 in lowercase hex; blank lines and `#` comments SHALL be ignored. A file that
cannot be read, that its group or other users may write, has an invalid line, repeats a name or
a hash, or lists no tokens SHALL stop the node before it listens, with an error naming the file
and the line.

#### Scenario: Open without a token file
- **WHEN** a node starts without `--auth-tokens`
- **THEN** reads, writes, cluster status, metrics and admin operations answer without a token, as before

#### Scenario: Invalid token file rejected
- **WHEN** a node starts with a token file whose third line has the role `owner`
- **THEN** it exits with a non-zero code before listening, and the error names the file and line 3

#### Scenario: Token file anyone may change rejected
- **WHEN** a node starts with a valid token file whose mode is 0666
- **THEN** it exits with a non-zero code before listening, and the error names the file and its mode

#### Scenario: Token file the group may change rejected
- **WHEN** a node starts with a valid token file whose mode is 0664
- **THEN** it exits with a non-zero code before listening, and the error names the file and its mode, while modes 0644, 0640, 0440 and 0600 are accepted

### Requirement: Bearer tokens
With a token file, every client API request except `GET` (and `HEAD`) `/health/live` and
`/health/ready` SHALL carry `Authorization: Bearer TOKEN` for a token in the file. A missing or
unknown token SHALL get `401` with code `unauthorized` and a `WWW-Authenticate: Bearer` header,
in the API's error format, before the request reaches its handler. The node SHALL keep only the
hashes of tokens, and the peer API SHALL NOT be affected.

#### Scenario: Health stays open
- **WHEN** `/health/live` and `/health/ready` are requested without a token from a ready node with a token file
- **THEN** both answer `200`

#### Scenario: Other methods on the health paths need a token
- **WHEN** `POST /health/live` is sent to a node with a token file, once without a token and once with a valid one
- **THEN** the first gets `401` and the second `405`

#### Scenario: Request without a token refused
- **WHEN** a client puts a key without an `Authorization` header to a node with a token file
- **THEN** the response is `401` with code `unauthorized` and a `WWW-Authenticate: Bearer` header, and the key is not written

#### Scenario: Unknown token refused
- **WHEN** a client sends a bearer token whose hash is not in the token file
- **THEN** the response is `401` with code `unauthorized`

#### Scenario: Authenticated cluster replicates
- **WHEN** three nodes share a token file and a client writes at `all` through one node with a `write` token
- **THEN** the value is read back at `all` through another node with a `read` token

### Requirement: Roles
Roles SHALL be ordered, each allowing everything the previous one allows: `monitor` (`GET
/metrics`, `GET /v1/cluster`), `read` (plus `GET /v1/kv/{key}` and `GET /v1/scan`), `write`
(plus `PUT` and `DELETE /v1/kv/{key}`) and `admin` (plus `POST /v1/admin/...`). Any other path
SHALL need a token of any role. A known token with too low a role SHALL get `403` with code
`forbidden` and a message naming the role needed.

#### Scenario: Roles limit what a token can do
- **WHEN** tokens with each role get, put and delete a key, scan, request cluster status and metrics, and start a repair
- **THEN** each request succeeds exactly when the role allows it, and otherwise gets `403` with code `forbidden` naming the role needed

### Requirement: Token file changes without a restart
A node SHALL notice a change to its token file within 5 seconds. A changed file that is valid
SHALL replace the tokens without a restart. A changed file that cannot be read or is invalid
SHALL be logged as an error and SHALL leave the previous tokens in effect, as SHALL a file that
its group or other users may write.

#### Scenario: Token revoked without a restart
- **WHEN** a token's line is removed from the token file of a running node and a new token's line is added
- **THEN** within 5 seconds the removed token gets `401` and the new token is accepted

#### Scenario: Broken token file keeps the previous tokens
- **WHEN** the token file of a running node is replaced by one with an invalid line
- **THEN** the tokens from the previous file keep working and an error naming the file is logged

### Requirement: Warning about unprotected traffic
A node with a token file and a `--tls` mode other than `all` SHALL log a warning at startup:
without client TLS that tokens travel in plain text, without peer TLS that the peer API is not
authenticated.

#### Scenario: Warning without TLS
- **WHEN** a node starts with `--auth-tokens` and `--tls off`
- **THEN** its log has a warning that names both the plain-text tokens and the unauthenticated peer API
