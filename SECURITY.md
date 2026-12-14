# Security policy

## Status

TideDB is a learning and portfolio project, not a production database. In particular it has
**no authentication and no TLS**: anyone who can reach a node's client port (7070) can read,
write and run admin operations, and anyone who can reach the peer port (7071) can act as a node.

Run it only on trusted networks. The defaults bind to `127.0.0.1`; the Helm chart's optional
NetworkPolicy restricts the peer port to TideDB pods, and the compose file publishes ports on
`127.0.0.1` only. Encryption and authentication are on the roadmap.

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
