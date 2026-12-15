## ADDED Requirements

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
