# Security policy

## Status

TideDB is a learning and portfolio project, not a production database. In particular it has
**no authentication of clients**: anyone who can reach a node's client port (7070) can read,
write and run admin operations. Authentication is the next item on the roadmap.

TLS is available and off by default (`--tls`, see
[docs/operations.md](docs/operations.md#tls)):

- `--tls client` serves the client API over HTTPS, so client traffic is encrypted and clients
  can check they reach a real node.
- `--tls peer` makes the node-to-node API mutual TLS: only nodes with a certificate from the
  cluster's CA can join, replicate or repair, and a node checks that a peer's certificate
  names the address it dialled. Without it, anyone who can reach the peer port (7071) can act
  as a node.
- `--tls all` does both; the Helm chart's `tls.enabled` uses it.

Run TideDB only on trusted networks, with `--tls all` wherever the network is shared. The
defaults bind to `127.0.0.1`; the Helm chart's optional NetworkPolicy restricts the peer port to
TideDB pods, and the compose demo (plain HTTP) publishes ports on `127.0.0.1` only. The chart's
generated CA key is stored in a Kubernetes Secret, readable by anyone who can read Secrets in
the namespace; use `tls.existingSecret` with your own CA for anything that matters.

What the project does to stay safe within that scope: the container runs as non-root with a
read-only root filesystem, images are scanned with Trivy in CI (the build fails on fixable
critical or high findings) and carry SBOM and provenance attestations, dependencies are pinned
and must be at least 7 days old, and GitHub Actions are pinned by commit SHA.

## Supported versions

Only the latest release receives fixes.

## Reporting a vulnerability

Please report vulnerabilities privately through GitHub's
[private vulnerability reporting](https://github.com/andreibadescu/tidedb/security/advisories/new)
rather than in a public issue. Include the version, a description, and steps to reproduce.
You can expect an answer within a week.
