# Proposal: TLS for clients and between nodes

## Why

Every byte TideDB sends travels in plain text: client reads and writes, and between nodes the
gossip, replicated writes, hints and repair data. Anyone on the network path can read the data,
and anything that can reach a node's peer port can pretend to be a cluster member: send it
gossip, write replicas or stream its data away. The README and SECURITY.md list this as the
first gap before TideDB could hold data that matters.

## What changes

- **Node:** a `--tls off|client|peer|all` setting with `--tls-cert`, `--tls-key` and `--tls-ca`
  (PEM files; also `TIDEDB_TLS*` variables). `client` serves the client API (data, admin,
  health, metrics) over HTTPS. `peer` makes the node-to-node API mutual TLS: each side presents
  a certificate signed by the cluster's CA and checks the other's, and a node also checks that
  a peer's certificate matches the address it dialled. `all` does both. Bad settings or
  unreadable files stop the node at startup with a clear message. Failed handshakes are
  logged and counted in `tidedb_tls_handshake_failures_total{api}`. The default stays `off`.
- **CLI:** `https://` node addresses with `--ca-cert` (`TIDEDB_CA_CERT`) to trust a private CA,
  and `tidedb certs ca` / `tidedb certs node` to create a CA and node certificates (ECDSA P-256,
  usable as server and client certificates) without OpenSSL.
- **Container image:** the health check reads the node address from `TIDEDB_NODE`, so it also
  works when the client API uses TLS.
- **Helm chart:** `tls.enabled` runs the cluster with `--tls all`, from an existing Secret
  (`tls.crt`, `tls.key`, `ca.crt`, e.g. from cert-manager) or from a CA and certificate the chart
  generates once and keeps across upgrades; probes, the `helm test` pod, the CLI inside pods and
  the ServiceMonitor switch to HTTPS. `scripts/k8s-e2e.sh --tls` runs the end-to-end test that
  way, in the test VM.
- **Test VM:** `scripts/vm-check k8s-tls` runs the TLS end-to-end test; `scripts/vm-check`
  checks the test-VM lock before building the image, and `scripts/vm delete` also deletes the
  VM's data disk.
- **Build:** the TLS library uses `ring`, which contains C and assembly, so the image's
  cross-compiling build stage also sets the C compiler for the target.
- Docs: configuration, how TLS works in TideDB and how to set it up and rotate certificates.

## Who benefits

Operators who run TideDB on a shared network: data in transit is encrypted, and only nodes
holding a certificate from the cluster's CA can join or receive replicas.

## Out of scope

- Authenticating clients (tokens and roles): the next change. Until then any client that can
  reach the client port can read and write.
- Reloading certificates without a restart, certificate revocation lists, and migrating a running
  plain-text cluster to TLS without downtime (all nodes must restart with the new setting).
- TLS in the docker compose demo stack, which stays a local, plain-text demo.
