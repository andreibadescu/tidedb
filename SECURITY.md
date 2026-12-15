# Security policy

## Status

TideDB is a learning and portfolio project, not a production database. Its protections are off
by default, so a node started without options accepts anyone who can reach its ports. The
defaults bind to `127.0.0.1`.

TLS (`--tls`, see [docs/operations.md](docs/operations.md#tls)):

- `--tls client` serves the client API over HTTPS, so client traffic is encrypted and clients
  can check they reach a real node.
- `--tls peer` makes the node-to-node API mutual TLS: only nodes with a certificate from the
  cluster's CA can join, replicate or repair, and a node checks that a peer's certificate
  names the address it dialled. Without it, anyone who can reach the peer port (7071) can act
  as a node. The node refuses a private key file that other users can read.
- `--tls all` does both; the Helm chart's `tls.enabled` uses it.

Authentication (`--auth-tokens`, see
[docs/operations.md](docs/operations.md#authentication)): every client request except the
health probes needs a bearer token whose role (`monitor`, `read`, `write`, `admin`) allows it.
The node stores only SHA-256 hashes of the tokens and re-reads the token file when it changes, so
a leaked token is revoked without a restart. It refuses a token file that its group or other
users may change, since that would let them give themselves an admin token, and the CLI warns
about a token file other users can read. The Helm chart's `auth.enabled` uses it. Tokens travel
in request headers, so use authentication together with `--tls all`; a node warns at startup
when it is not. Refused requests and admin operations are logged with the token's name (never
the token) and the request path, which for key requests contains the key: keep secrets out of
key names, or protect the logs like the data.

The Kubernetes operator (`operator.enabled`) runs with a Role limited to its own release: it can
read its TideDBCluster and StatefulSet, change the StatefulSet's replica count (not its pod
template), list and delete volume claims, and record events. It cannot read Secrets; the chart
mounts only the CA certificate and the admin token into its pod. Anyone who can change the
TideDBCluster's `spec.replicas` can make it decommission nodes, as they could scale the
StatefulSet.

Known limits: no per-key permissions, tokens do not expire on their own, failed attempts are
counted and logged but not rate-limited, there are no certificate revocation lists
(certificates are replaced by restarting nodes), and the docker compose demo runs without TLS or
authentication (it publishes ports on `127.0.0.1` only). The Helm chart's generated CA key and
tokens are stored in Kubernetes Secrets, readable by anyone who can read Secrets in the
namespace; use `tls.existingSecret` and `auth.existingSecret` for anything that matters. The
chart's optional NetworkPolicy restricts the peer port to TideDB pods.

What the project does to stay safe within that scope: the container runs as non-root with a
read-only root filesystem, images are scanned with Trivy in CI (the build fails on fixable
critical or high findings) and carry SBOM and provenance attestations, dependencies are pinned
and must be at least 7 days old, and GitHub Actions are pinned by commit SHA.

**Dependencies.** `scripts/dev --net ./check security` and the CI check job run cargo-deny with
`deny.toml` on every package in `Cargo.lock`: its licence must be on a short list of permissive
licences (Apache-2.0, Apache-2.0 WITH LLVM-exception, BSD-3-Clause, BSL-1.0, ISC, MIT,
Unicode-3.0, Zlib), it must have no RustSec advisory (vulnerability, unsound, unmaintained or
yanked) unless `deny.toml` ignores that advisory with a reason, and it must come from crates.io.
A new licence or an ignored advisory is a reviewed change to `deny.toml`. The check reads the
current advisory database, so a commit that passed can fail later when an advisory is published;
the fix is an update (still at least 7 days old) or a documented exception.

## Supported versions

Only the latest release receives fixes.

## Reporting a vulnerability

Please report vulnerabilities privately through GitHub's
[private vulnerability reporting](https://github.com/andreibadescu/tidedb/security/advisories/new)
rather than in a public issue. Include the version, a description, and steps to reproduce.
You can expect an answer within a week.
