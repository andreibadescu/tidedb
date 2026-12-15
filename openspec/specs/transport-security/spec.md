# transport-security Specification

## Purpose

Encrypts traffic to and between TideDB nodes and lets only nodes with a certificate from the
cluster's CA take part in the cluster.

## Requirements

### Requirement: TLS settings
A node SHALL accept `--tls off|client|peer|all` (default `off`) with `--tls-cert`, `--tls-key`
and `--tls-ca` PEM files, each also settable through its `TIDEDB_*` environment variable.
Modes other than `off` SHALL require a certificate and key, and `peer` and `all` SHALL also
require a CA. A missing setting SHALL fail validation with exit code 2 and a message naming
the flag; a file that cannot be read or parsed SHALL stop the node before it listens, naming
the file.

#### Scenario: Plain text by default
- **WHEN** a node starts without TLS settings
- **THEN** both APIs answer plain HTTP as before

#### Scenario: Missing TLS file setting rejected
- **WHEN** a node starts with `--tls all` and no `--tls-ca`
- **THEN** it exits with code 2 and an error that names `--tls-ca`

#### Scenario: Unreadable certificate rejected
- **WHEN** a node starts with `--tls client` and a `--tls-cert` path that does not exist or is not a certificate
- **THEN** it exits with a non-zero code before listening, and the error names the file

### Requirement: Client API over HTTPS
With `--tls client` or `all`, the client API SHALL be served only over HTTPS with the node's
certificate.

#### Scenario: HTTPS with the cluster CA
- **WHEN** a client that trusts the CA sends a write and a read over HTTPS
- **THEN** both succeed

#### Scenario: Plain HTTP refused on a TLS port
- **WHEN** a client sends a plain HTTP request to the client port of a node with `--tls client`
- **THEN** no HTTP response is returned and the node counts a failed client handshake

#### Scenario: Untrusted server certificate rejected
- **WHEN** a client that does not trust the cluster CA connects over HTTPS
- **THEN** the client rejects the connection

### Requirement: Mutual TLS between nodes
With `--tls peer` or `all`, the peer API SHALL require a client certificate signed by the
`--tls-ca` CA, and a node calling a peer SHALL present its certificate, trust only that CA and
check that the peer's certificate names the address it dialled.

#### Scenario: TLS cluster forms and replicates
- **WHEN** three nodes with certificates from one CA start with `--tls all`
- **THEN** they converge, a quorum write through one node is readable at `all` through another

#### Scenario: Node from another CA cannot join
- **WHEN** a node whose certificate comes from a different CA starts with the cluster's seed
- **THEN** it never becomes a member of the cluster and the cluster's peers count failed peer handshakes

#### Scenario: Peer API refuses a client without a certificate
- **WHEN** a client without a certificate connects to the peer port of a node with `--tls peer`
- **THEN** the handshake fails and no request reaches the peer API

#### Scenario: Peer certificate must name the dialled address
- **WHEN** a node dials a peer whose certificate is signed by the cluster CA but does not name the dialled host
- **THEN** the call fails and that peer is not reached

### Requirement: Handshake failures are visible
Each node SHALL count failed or timed-out TLS handshakes in
`tidedb_tls_handshake_failures_total{api}` (`api` is `client` or `peer`) and log them at debug
level.

#### Scenario: Failed handshakes counted
- **WHEN** plain HTTP is sent to a TLS client port
- **THEN** `tidedb_tls_handshake_failures_total{api="client"}` increases

### Requirement: Protected private key
A node SHALL refuse to start with a `--tls-key` file whose permissions give other users any
access, or give its group any access, except that a key file owned by root MAY be readable (not
writable) by its group. The error SHALL name `--tls-key`, the file, its mode and how to restrict
it, and the node SHALL stop before it listens.

#### Scenario: Key readable by other users refused
- **WHEN** a node starts with `--tls client` and a `--tls-key` file with mode 0644, or one owned by the node's user with mode 0640
- **THEN** it exits with a non-zero code before listening, and the error names `--tls-key`, the file and its mode

#### Scenario: Protected key accepted
- **WHEN** the key file has mode 0600 or 0400, or is owned by root with mode 0440 as in a Kubernetes Secret volume
- **THEN** the node starts and serves TLS
