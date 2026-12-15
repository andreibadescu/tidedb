## ADDED Requirements

### Requirement: HTTPS nodes and private CAs
The CLI SHALL talk to `https://` node addresses, verifying the server certificate against the
system's roots plus the CA given with `--ca-cert` (`TIDEDB_CA_CERT`). An address without a
scheme SHALL keep meaning plain HTTP.

#### Scenario: CLI with a private CA
- **WHEN** `tidedb --node https://127.0.0.1:PORT --ca-cert ca.crt put k v` and `get k` run against a node with `--tls client`
- **THEN** both succeed, and without `--ca-cert` the command exits 1 with a certificate error

### Requirement: Certificate generation
`tidedb certs ca --out DIR` SHALL create a CA (`ca.crt`, `ca.key`), and `tidedb certs node --ca DIR
--out DIR --name NAME --host H...` SHALL create `NAME.crt` and `NAME.key` signed by it, valid for
server and client authentication, naming every `--host` plus `localhost` and `127.0.0.1`.
Private keys SHALL be written with mode 0600 and existing files SHALL NOT be overwritten.

#### Scenario: Certificates for a cluster
- **WHEN** a CA and node certificates are created with `tidedb certs` and used to start nodes with `--tls all`
- **THEN** the nodes form a cluster, the key files have mode 0600, and repeating a command refuses to overwrite its files
