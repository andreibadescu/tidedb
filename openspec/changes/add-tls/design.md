# Design: TLS for clients and between nodes

## Context

A node has two HTTP/1.1 listeners, both served by one loop (`http.rs`, hyper over Tokio): the
client API (7070) and the peer API (7071). Nodes call each other through one `reqwest` client
(`transport.rs`); the CLI and the benchmark use `reqwest` too. TLS (Transport Layer Security)
wraps a TCP connection so that what passes through it is encrypted and the server proves who it
is with a certificate; in *mutual* TLS the client proves who it is as well.

## Decisions

### Library: rustls with the ring provider

rustls is a TLS library written in Rust, used through `tokio-rustls` on the server side and
`reqwest`'s `rustls-no-provider` feature on the client side. It needs a cryptography provider;
TideDB uses `ring`. The other provider, `aws-lc-rs`, needs CMake and a much larger C build,
which would slow the image build and the cross-compiled arm64/amd64 images. `ring` contains C
and assembly, so the Dockerfile's cross-compiling build stage sets `CC_<target>` as well as the
linker. Versions (all published at least 7 days before this change): rustls 0.23.48,
tokio-rustls 0.26.6, rcgen 0.14.12 (certificate generation), ring 0.17.14. TLS 1.2 and 1.3 are
allowed (rustls's defaults); everything older is not.

rustls 0.23.48 marks its ring provider deprecated because ring has no post-quantum key
exchange (a key exchange that a future quantum computer could not break, which matters for
recorded traffic that someone may try to decrypt years later). TideDB keeps ring for now, with
the deprecation allowed in exactly one place (`tls::provider`) and in the CLI: the classic key
exchange it offers (X25519, P-256) is secure against today's attackers, and moving to a
post-quantum provider is a separate decision with the C build cost above.

### One setting, three files

| Setting | Meaning |
|---|---|
| `--tls off` (default) | plain HTTP on both ports, as before |
| `--tls client` | the client API is HTTPS only; the peer API stays plain |
| `--tls peer` | the peer API is mutual TLS; the client API stays plain |
| `--tls all` | both |
| `--tls-cert` / `--tls-key` | the node's certificate chain and private key, PEM; required unless `off` |
| `--tls-ca` | the CA certificate(s) that sign the cluster's node certificates, PEM; required for `peer` and `all` |

One certificate serves both ports and both directions, so it must allow server and client
authentication (extended key usages `serverAuth` and `clientAuth`) and name every address the
node is reached by: its advertised peer host, its client host, and `localhost` for the
container health check. `Config::validate` rejects missing files for the mode with a message
that names the flag (exit code 2, like other invalid settings). The files are read and parsed
once at startup; a file that cannot be read or parsed stops the node with the path and reason
before it listens. Rotating a certificate means restarting the node.

A plain HTTP request to a TLS port fails the handshake; TideDB does not redirect it.

### Peer authentication and the dialled name

The peer listener uses rustls's `WebPkiClientVerifier` with the CA as the only root, so a
connection without a client certificate signed by that CA is refused during the handshake,
before any request is read. The peer client trusts only the same CA (no system roots) and
presents the node's certificate. It also checks that the server's certificate names the host it
dialled, the advertised address from gossip or the seed list. A node therefore cannot be
impersonated by another holder of a cluster certificate at a different address, and a stolen
certificate is limited to the names in it.

A node with a certificate from another CA, or with `--tls off` in a TLS cluster, cannot gossip
with the others, so it never becomes a member. Mixed clusters are not supported: switching
modes means restarting every node.

### Serving

`http::serve` takes an optional `TlsServer` (the acceptor plus the API's failure counter). Each
accepted connection finishes its handshake in the connection's own task, within
`tls::HANDSHAKE_TIMEOUT` (10 seconds), so a slow or silent client cannot block the accept loop;
a graceful stop abandons handshakes in progress. The server offers ALPN `http/1.1` only. A failed or timed-out handshake is logged at debug level (it is normal internet
noise on an exposed port) and counted in `tidedb_tls_handshake_failures_total{api="client"|"peer"}`.
Graceful drain and the test cluster's "crash" (aborting the task) behave as before.

### Clients

`reqwest` without a built-in provider needs a TLS configuration even for plain HTTP, and its
default one loads the system's certificates, which the slim runtime image does not have (so
building the client would fail). Every client that only talks plain HTTP (the peer transport
without `--tls peer`, the CLI and the benchmark against `http://` addresses, the tests) is
therefore given a rustls configuration that trusts nothing. The node's TLS configurations name
the ring provider explicitly; the CLI installs ring as the process-wide default for `reqwest`'s
HTTPS path. The CLI accepts `https://` addresses (plain `host:port` still means HTTP).
`--ca-cert FILE` adds a private CA to the system's trusted roots (`rustls-platform-verifier`);
without system roots (the image), HTTPS works only with `--ca-cert`.

`tidedb certs ca --out DIR` writes `ca.crt` and `ca.key`; `tidedb certs node --ca DIR --out DIR
--name NAME --host H...` writes `NAME.crt` and `NAME.key` signed by that CA, with every `--host`
as a DNS or IP subject alternative name, both key usages, and `localhost` and `127.0.0.1` added.
The CA is limited to signing end-entity certificates (path length 0). Validity: `--days`,
3650 for the CA and 825 for node certificates, starting an hour in the past to tolerate clocks
a little behind. Private keys are written with mode 0600 and never overwritten (files are
created with `create_new`, after checking that none of the outputs exists).

### Kubernetes

`tls.enabled: true` sets `TIDEDB_TLS=all` and mounts a Secret with `tls.crt`, `tls.key` and
`ca.crt` read-only at `/etc/tidedb/tls`, with mode 0440 so only the TideDB group (`fsGroup`)
reads the key:

- `tls.existingSecret` names a Secret the operator provides (for example from cert-manager).
- Otherwise the chart creates one with Helm's `genCA` and `genSignedCert` (RSA 2048, valid
  `tls.generatedDays`, default 3650), with SANs
  for every pod's peer DNS name (`*.<peer service>.<namespace>.svc[.<domain>]`), the client
  Service names, `localhost` and `127.0.0.1`. It uses `lookup` to keep an existing generated
  Secret on upgrade, so `helm upgrade` does not hand the pods a new CA mid-rollout, and marks it
  `helm.sh/resource-policy: keep`.

The container also gets `TIDEDB_NODE=https://localhost:7070` and `TIDEDB_CA_CERT`, so the image
health check, `kubectl exec ... tidedb ...` and `scripts/k8s-scale-down.sh` work unchanged.
Probes use `scheme: HTTPS` (the kubelet does not verify the certificate). The `helm test` pod
mounts the CA. The ServiceMonitor scrapes over HTTPS with the CA and the client Service name;
annotation-based scraping gets `prometheus.io/scheme: https`.

`scripts/k8s-e2e.sh --tls` installs with `tls.enabled=true`, copies the generated CA into its
client pod (`TIDEDB_CA_CERT`), addresses the Service as `https://tidedb:7070`, checks that plain
HTTP is refused and that the generated Secret survives the upgrades, and scrapes metrics through the API server's pod proxy
(`pods/https:NAME:7070/proxy/metrics`), which works in both modes. `scripts/vm-check k8s-tls`
runs it in the test VM. Before building the image, `scripts/vm-check` runs `scripts/vm
lock-free`, so a lock held by another project no longer costs an image build (review note on
`add-test-vm`). `scripts/vm delete` also passes `--data` to `colima delete`, which otherwise
keeps the VM's data disk (several GB on a tight Mac disk); one such leftover was found while
working on this change.

## Risks

- **Expired or wrong certificates stop the cluster.** Startup and handshake errors name the
  file or the peer; docs/operations.md has a runbook for rotation.
- **CPU.** TLS adds handshake and encryption cost; connections are pooled, so handshakes are
  rare. Benchmarks with TLS are not part of this change.
- **Generated CA key lives in a Secret.** Anyone who can read Secrets in the namespace can mint
  cluster certificates; production clusters should use `tls.existingSecret`.
