# Design: authenticate clients with tokens

## Context

The client API (7070) is served by one axum router (`api.rs`) inside the serve loop that TLS
added (`http.rs`). The peer API (7071) is protected by mutual TLS when `--tls peer` is on.
*Authentication* answers "who is calling?", *authorization* answers "may they do this?". This
change adds both to the client API, with the smallest scheme that is safe: bearer tokens with
a role each.

## Decisions

### Bearer tokens, stored as hashes

A *token* is a long random secret that a client sends with every request, in the standard HTTP
header `Authorization: Bearer <token>`. The node does not keep the tokens themselves: the token
file holds the SHA-256 hash of each one, so a copy of the file (a backup, a Kubernetes Secret
read by the wrong person) does not let anyone log in. To check a request the node hashes the
token it received and looks the hash up.

Passwords are stored with deliberately slow hashes (bcrypt, Argon2) because people pick
guessable ones. TideDB tokens are 256 random bits (`tidedb token create`), which no one can
guess or brute-force from the hash, so a fast hash is safe and keeps the per-request cost at
about a microsecond. Looking the hash up in a map instead of comparing the token byte by byte
also means response timing cannot reveal how much of a guessed token was right: an attacker
cannot steer the hash of a guess toward a stored one.

Token format from the CLI: `tdb_` followed by 64 hex digits (32 bytes from the operating
system's random generator, through `ring`). The node accepts any token whose hash is in the
file, so tokens made with other tools work too; the docs recommend the CLI.

Alternatives considered:

- **Client certificates** (mutual TLS on the client API): strong, but revoking one needs
  revocation lists or a new CA, every client language needs certificate handling, and the
  probes and scrapers would need certificates too.
- **Signed tokens (JWT)**: need key management, expiry and clock checks; they shine with a
  separate login service, which TideDB does not have.
- **Passwords with HTTP Basic auth**: need a slow hash on every request or a session layer.

### The token file

```
# NAME       ROLE     SHA-256 OF THE TOKEN
app          write    sha256:3b4f...e1   (64 lowercase hex digits)
prometheus   monitor  sha256:9a0c...7d
ops          admin    sha256:51d2...0f
```

Plain text, one token per line, fields separated by spaces or tabs; blank lines and lines
starting with `#` are ignored. Names are 1-64 letters, digits, `.`, `_` or `-` and must be
unique (they appear in logs, never the token). A hash may appear once. A file with no tokens is
an error, because it would lock everyone out. At startup any problem stops the node before it
listens, with the file, the line number and the reason (exit code 1, like an unreadable TLS
file). `--auth-tokens` itself is validated like other settings (an empty path exits with 2).

### Roles

| Role | Allows |
|---|---|
| `monitor` | `GET /metrics`, `GET /v1/cluster` |
| `read` | the above, plus `GET /v1/kv/{key}` |
| `write` | the above, plus `PUT` and `DELETE /v1/kv/{key}` |
| `admin` | everything, including `POST /v1/admin/...` (repair, cleanup, decommission, remove) |

Roles are ordered, so a check is one comparison and the table fits in an operator's head.
`/health/live` and `/health/ready` stay open: the kubelet and the image health check call them
without credentials, and they reveal only "live" or "ready". Any other path (unknown endpoints)
needs a valid token of any role before it gets its `404`, so the API cannot be explored without
one.

The check is an axum middleware layer on the client router that maps the method and path to
the role needed, before the handler runs. Outcomes:

- no `Authorization` header, or not `Bearer`: `401`, code `unauthorized`, "missing bearer
  token", header `WWW-Authenticate: Bearer realm="tidedb"`;
- a token whose hash is not in the file: `401`, code `unauthorized`, "invalid token";
- a known token with a lower role: `403`, code `forbidden`, naming the token's role and the role
  needed.

Bodies use the API's existing error format. Refused requests do not reach the handlers, so they
are not counted in `tidedb_requests_total`; they are counted in
`tidedb_auth_failures_total{reason="missing"|"invalid"|"forbidden"}` (all three present with 0
when authentication is on). `401`s are logged at debug level (noise on an exposed port);
`403`s at info with the token's name, because a valid token used beyond its role is worth
seeing. Admin operations are logged at info with the token's name.

### Changing tokens without a restart

A background task reads the file every 2 seconds and compares it with the last content it
read. A changed, valid file replaces the token set at once (logged at info with the number of
tokens). A changed file that cannot be read or parsed is logged once at error level, and the
node keeps the previous tokens: failing open would let everyone in, and failing closed would
take the cluster down for a typo. `tidedb_auth_token_file_valid` is 1 while the latest content
is in use and 0 while a broken file is being ignored, so a revocation that did not take effect
can be alerted on. Writing the file atomically (write a new file, then rename it over the old
one) avoids reading half-written content; Kubernetes updates mounted Secrets that way.

The task is one of the node's server tasks: it stops on graceful shutdown and is dropped by the
test cluster's simulated crash, like the listeners.

### What stays unprotected, and the warning

Authentication covers the client API. Tokens travel in the request headers, so without `--tls
client` (or `all`) anyone on the network path can copy them; without `--tls peer` anyone who
can reach the peer port can still act as a node and read or write replicas. A node started with
`--auth-tokens` and a `--tls` mode other than `all` logs one warning at startup naming the
missing protection. It does not refuse to start: local tests and single-machine setups behind a
firewall are legitimate.

### CLI

- The token comes from `TIDEDB_TOKEN` or from the file named by `--token-file`
  (`TIDEDB_TOKEN_FILE`), with surrounding whitespace removed. There is no `--token` flag:
  command lines are visible to other users of the machine (`ps`) and end up in shell history.
  Setting both is an error, so a stale variable never silently wins. The header is marked
  sensitive so it is never logged.
- A `401` adds a hint: "set TIDEDB_TOKEN or --token-file" when no token was given, "the node did
  not accept the token" otherwise.
- `tidedb token create --name NAME --role ROLE --out FILE` writes a new token to FILE (mode
  0600, never overwriting) and prints the token-file line (`NAME ROLE sha256:...`) on stdout,
  so the token itself never appears on the terminal.
- `tidedb metrics` prints the node's `/metrics`. Scrapers that cannot send a header, and the
  kind test (the Kubernetes API server's pod proxy drops the caller's `Authorization` header),
  use it through `kubectl exec`.
- `tidedb bench` sends the token too.

### Helm chart

`auth.enabled: true` mounts a Secret at `/etc/tidedb/auth` (mode 0440, readable by the TideDB
group only) and sets `TIDEDB_AUTH_TOKENS=/etc/tidedb/auth/tokens` and, for `kubectl exec ...
tidedb ...` and `scripts/k8s-scale-down.sh`, `TIDEDB_TOKEN_FILE=/etc/tidedb/auth/admin-token`.
The Secret is mounted as a directory (not `subPath`), so the kubelet refreshes it when the
Secret changes and the nodes pick up new tokens without restarting.

- `auth.existingSecret` names a Secret with `tokens`, `admin-token` and, for the ServiceMonitor,
  `monitor-token`.
- Otherwise the chart generates one with an `admin` and a `monitor` token (`tdb_` and 48 random
  letters and digits, about 285 bits, from Helm's `randAlphaNum`) and the token file with their
  `sha256sum`. Like the TLS Secret it uses `lookup` to keep the existing Secret on upgrade and
  `helm.sh/resource-policy: keep`. More tokens are added by editing its `tokens` key; the chart
  keeps the edited Secret.

The `helm test` pod mounts only `admin-token`. The ServiceMonitor sends the monitor token
(`authorization` with `type: Bearer`). Annotation-based scraping cannot send a token; the values
comment says so.

`scripts/k8s-e2e.sh --auth` installs with `auth.enabled=true`, gives the client pod the admin
token through `TIDEDB_TOKEN_FILE`, and checks that a request without a token gets `401`, that
the monitor token cannot write (`403`), that a token added to the Secret is accepted by every
pod without a restart, and that the generated Secret survives the upgrades. Metrics are read
with `kubectl exec POD -- tidedb metrics` in every mode. `scripts/vm-check k8s-secure` runs
`--tls --auth` (replacing `k8s-tls`, so `all` still runs three checks), and the CI matrix
entry that ran with `--tls` runs with `--tls --auth`.

### Review notes folded in from the TLS change

- **Private key permissions.** A key file that other users can read is a leaked key. At
  startup the node refuses a `--tls-key` whose mode gives any access to other users, or any
  group access, except that a key owned by root may be readable (not writable) by its group:
  Kubernetes mounts Secret files as root-owned with the pod's group, and the chart uses mode
  0440. This is the rule PostgreSQL applies to its server key. The error names the file, its
  mode and the fix (`chmod 600`). `tidedb certs` already writes keys with 0600; the test
  helpers that write keys with the default mode change to 0600.
- **`--days` bounds.** A test pins that `tidedb certs ca|node --days` outside 1 to 36500 exits 1
  without writing files, and that both bounds are accepted.

## Risks

- **Lost admin token.** With the generated Secret, read it back with `kubectl get secret`;
  otherwise add a new admin line to the token file (the file holds hashes, so this needs file
  access, not the old token).
- **Tokens in environment variables** are visible to processes of the same user. The chart uses
  files; the docs prefer `--token-file` on shared machines.
- **A broken token file is ignored, not applied.** The previous tokens stay valid until the file
  is fixed; the error log and `tidedb_auth_token_file_valid` make that visible.
- **Kubernetes Secret refresh is not instant** (the kubelet syncs within about a minute or
  two), so on Kubernetes a revocation takes that long; outside it, 2 seconds.
