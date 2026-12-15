# Proposal: authenticate clients with tokens

## Why

With TLS, traffic is encrypted and only nodes holding a certificate from the cluster's CA can
join. But anyone who can reach a node's client port (7070) can still read and write every key,
decommission nodes and run repairs. README and SECURITY.md name client authentication as the
next gap before TideDB could hold data that matters.

## What changes

- **Node:** `--auth-tokens FILE` (`TIDEDB_AUTH_TOKENS`) turns authentication on. The file lists
  one token per line as `NAME ROLE sha256:HEX`; the node keeps only the SHA-256 hashes, never
  the tokens. Every client API request except the health probes must then carry
  `Authorization: Bearer TOKEN`. Four roles, each allowing what the one before it does:
  `monitor` (metrics, cluster status), `read` (plus reading keys), `write` (plus writing and
  deleting keys) and `admin` (plus the admin operations). A missing or unknown token gets `401
  unauthorized`; a token whose role is too low gets `403 forbidden`. The node re-reads the file
  when it changes, so tokens can be added and revoked without a restart; a broken file keeps
  the previous tokens in effect. Failures are counted in `tidedb_auth_failures_total{reason}`
  and `tidedb_auth_token_file_valid` shows whether the latest file is in use. A node with
  authentication but without `--tls all` warns at startup about what stays unprotected. The
  default stays open.
- **CLI:** the token comes from `TIDEDB_TOKEN` or a file (`--token-file`, `TIDEDB_TOKEN_FILE`);
  `tidedb token create` makes a random token and prints its line for the token file; `tidedb
  metrics` prints a node's metrics (with the token, which a plain scraper URL cannot send).
- **Helm chart:** `auth.enabled` runs the nodes with a token file from `auth.existingSecret` or
  from a Secret the chart generates once (an `admin` and a `monitor` token) and keeps across
  upgrades. The CLI inside the pods, `scripts/k8s-scale-down.sh` and the `helm test` pod use the
  admin token, the ServiceMonitor the monitor token. `scripts/k8s-e2e.sh --auth` tests it, and
  `scripts/vm-check k8s-secure` (replacing `k8s-tls`) runs the kind test with TLS and
  authentication together, as does the CI job that ran with TLS.
- **Review notes from the TLS change:** the node refuses a `--tls-key` file that other users can
  read (a key owned by root may be readable by its group, as Kubernetes mounts Secrets), and a
  test pins the `--days` bounds of `tidedb certs`.
- Docs: configuration, how authentication works, setting up and rotating tokens, the chart
  values, the metrics, README, SECURITY.md and CHANGELOG.md.

## Who benefits

Operators who share a network with other applications or people: only holders of a token can
read or write, monitoring gets a token that cannot touch data, and a leaked token can be revoked
in seconds without restarting the cluster.

## Out of scope

- Users with passwords, single sign-on (OIDC), signed expiring tokens (JWT) and client
  certificates as a login: tokens are enough for applications and operators, and simpler to
  rotate.
- Per-key or per-prefix permissions, token expiry dates, rate limiting of failed attempts and
  an audit log file (admin operations are logged with the token's name).
- Authentication on the peer API: mutual TLS (`--tls peer`) already decides who may act as a
  node.
- Authentication in the docker compose demo stack, which stays a local, open demo.
