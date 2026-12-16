# Changelog

All notable changes to TideDB. The format follows [Keep a Changelog](https://keepachangelog.com/)
and the project uses [semantic versioning](https://semver.org/).

## [Unreleased]

## [0.3.0] - 2026-12-16

### Added

- **Several regions.** `--region` (`TIDEDB_REGION`) names a node's region (a data centre or cloud
  region; zones are places inside it), stored in `node.json` like the zone.
  `--replication-factor` takes a number (copies in each region; without regions, as before) or a
  list such as `eu-west=3,us-east=2`; each region's copies are chosen by the zone walk among its
  own nodes, so a cluster without regions keeps its placement. A joining node with another
  setting is refused. With a list, a node without a region or in a region not listed refuses to
  start.
- **`local_quorum`.** A consistency level for reads, writes, deletes, scans and loads that waits
  for a majority of the key's copies in the coordinator's region only. Writes still go to every
  copy; hints and repair bring them to regions that missed them. `GET /v1/cluster` gives each
  member's `region` and the `replication` setting; `tidedb cluster status` shows a `REGION`
  column.
- **Helm chart:** `topology.fromNodeLabels` sets each node's zone and region from its
  Kubernetes node's `topology.kubernetes.io/zone` and `topology.kubernetes.io/region` labels
  (copied onto pods by Kubernetes 1.35 and later, read through the downward API) and spreads the
  pods across zones.
- A node warns, at most once a minute, when it hears from a 0.2 node while zones or regions are
  in use, and logs at debug level an added message field it could not decode.
- **Zone-aware replicas.** `--zone` (`TIDEDB_ZONE`) names a node's rack or availability zone,
  and each key's copies go to different zones first: with replication factor 3 and three zones,
  one copy per zone, so losing a zone keeps every key readable and writable at `quorum`. Nodes
  without a zone count as one zone, so clusters without zones keep their placement. The zone
  is stored in `node.json` and a start with another zone is refused. Zones travel at the end of
  the gossip and join messages, which 0.2 nodes still read, so a rolling upgrade keeps working;
  give nodes zones once every node is upgraded. `GET /v1/cluster` gives each member's `zone`
  and `tidedb cluster status` shows a `ZONE` column.
- **Paged scans.** `GET /v1/scan?cursor=&limit=&consistency=&values=` returns every key one page
  at a time in token order, merged from as many replicas as the consistency level needs (newest
  version of each key, deleted keys left out, values in base64), for the `read` role. The cursor
  is a position in token space, so it stays valid when nodes join or leave. `tidedb scan
  [--keys-only] [--limit N] [--cursor C]` follows the pages to the end and prints one JSON line
  per key; when a page fails it prints the cursor to resume from. Pages are counted as
  `tidedb_requests_total{op="scan"}`, replica requests as
  `tidedb_replica_requests_total{kind="scan"}`.
- **Storage engine:** `Engine::scan_page` reads one page of a token interval, starting at the
  SSTable block that holds the start position. A byte limit of 0 counts as 1, so a page always
  holds a record when one follows; a record larger than the page budget comes alone.
- **Backups and restore.** `tidedb cluster snapshot --to DIR|s3://BUCKET/PREFIX` takes a
  snapshot on every node (a memtable flush plus hard links of the SSTables, no copy on the
  node), copies the files to a directory or S3-compatible object storage (AWS Signature
  Version 4, `AWS_*` credentials, `--s3-endpoint`) and writes `backup.json` with every file's
  size and SHA-256 last. It holds every write acknowledged before it started and refuses to run
  with a member down. `tidedb restore --from ...` checks the node IDs and file names in
  `backup.json` before touching any file (so a crafted one cannot reach files outside the backup
  or the work directory) and every file's SHA-256, merges the snapshots of all
  nodes, loads the records with their timestamps into a cluster of any size and reads every key
  back (`--verify-only`, `--no-verify`, `--work-dir`).
- **API:** `POST`, `GET` and `DELETE` under `/v1/admin/snapshots` (take, list, download, delete
  node snapshots) and `POST /v1/admin/load` (records with their timestamps), for the `admin`
  role; the new error code `conflict` (409).
- `scripts/vm-check backup` backs up a cluster from the image to VersityGW and restores it into a
  new cluster.

### Changed

- The image contains Debian's CA certificates, so the CLI in it can reach HTTPS object storage.

### Fixed

- A seed node that restarted with no other seed to ask (pod 0 in the Helm chart) started with a
  ring of itself alone and, until a peer gossiped to it, acknowledged `quorum` writes stored only
  on itself. Nodes now keep the members they know in `members.json` in the data directory and
  start from them, so a restarted seed writes to the real replicas at once. Found by the kind
  end-to-end test (acknowledged writes missing after a rolling restart). The file is forced to
  disk (file and directory) unless `--unsafe-no-fsync` is set, and a file that lists a member
  twice or a member without tokens is ignored like an unreadable one. A received member state
  without ring positions is ignored, so it cannot reach the file and get it refused at the next
  start.
- `node.json` (the node's ID, generation and pinned zone and region) was renamed into place
  without an fsync and is rewritten every 10 seconds, so a host crash could leave it empty and
  the node unable to start. The file and the directory are now forced to disk unless
  `--unsafe-no-fsync` is set.

## [0.2.0] - 2026-12-15

### Added

- **TLS:** `--tls client|peer|all` serves the client API over HTTPS and makes the node-to-node
  API mutual TLS (only nodes with a certificate from the cluster's CA take part; a node checks
  that a peer's certificate names the address it dialled), with `--tls-cert`, `--tls-key` and
  `--tls-ca`. Failed handshakes are counted in `tidedb_tls_handshake_failures_total{api}`.
- **CLI:** `https://` node addresses with `--ca-cert`, and `tidedb certs ca|node` to create a
  CA and node certificates.
- **Helm chart:** `tls.enabled`, with a generated (kept across upgrades) or existing Secret;
  probes, `helm test` and the ServiceMonitor switch to HTTPS.
- **Authentication:** `--auth-tokens FILE` requires a bearer token with a role (`monitor`,
  `read`, `write`, `admin`) for every client request except the health probes; `401` and `403`
  answers, `tidedb_auth_failures_total{reason}` and `tidedb_auth_token_file_valid`. The node
  keeps only token hashes and re-reads the file when it changes.
- **CLI:** tokens from `TIDEDB_TOKEN` or `--token-file`, `tidedb token create` and
  `tidedb metrics`.
- **Helm chart:** `auth.enabled`, with a generated (kept across upgrades) or existing token
  Secret; the CLI in the pods, `helm test` and the ServiceMonitor use its tokens.
- **Kubernetes operator:** `tidedb-operator` (in the image) manages a `TideDBCluster` resource
  (CRD `tidedbclusters.tidedb.andreibadescu.com/v1alpha1`, with a scale subresource) and owns
  its StatefulSet's replica count: scaling in decommissions one node at a time, waits until it
  has left, removes its pod and deletes its volume claim; it waits while a node is down or a
  rollout runs, retries failed decommissions and reports its phase and events. The Helm chart's
  `operator.enabled` deploys it with a namespaced Role, so `helm upgrade --set replicaCount=N`
  scales safely in both directions.

### Changed

- The image's health check uses `TIDEDB_NODE` (default `127.0.0.1:7070`), so it also works with
  TLS. The image build compiles the C parts of the ring cryptography library for the target.
- The node refuses a `--tls-key` file that other users can read (a key owned by root may be
  readable by its group, as in a Kubernetes Secret volume).
- `scripts/vm-check k8s-secure` (TLS, authentication and the operator) replaces `k8s-tls`, and
  the second CI kind job runs with TLS, authentication and the operator.
- A decommission runs to the end even if the client that requested it disconnects, and a second
  request while it runs waits for its result instead of failing.
- The node also refuses a token file that its group may change, and only `GET` and `HEAD` reach
  the health probes without a token.
- The CLI warns when its token file can be read by other users; an empty `TIDEDB_TOKEN` counts
  as unset.
- `scripts/vm-check` takes the test-VM lock before it builds the image.
- **Operator hardening:** status and replica-count writes carry the `resourceVersion` the
  operator read, so a change made meanwhile (a raised `spec.replicas`, a `kubectl scale`, a
  second operator) is never overwritten or acted on; the operator looks again instead. Volume
  claims are matched by the StatefulSet's `volumeClaimTemplates` (every claim of a removed pod
  is deleted, whatever the template names). `tidedb-operator run --health-listen` serves
  `/health/live` and `/health/ready`, and the chart gives the operator liveness and readiness
  probes.
- **Dependency policy:** `./check security` and CI check every crate with cargo-deny
  (`deny.toml`): permissive licences only, no RustSec advisories, crates.io only.

### Security

- `serde_json` 1.0.157 fixes RUSTSEC-2026-0649 and RUSTSEC-2026-0650, found by the new
  dependency check.

## [0.1.1] - 2026-12-14

### Changed

- Container images are published for `linux/amd64` and `linux/arm64` (Apple Silicon, Graviton).
  The build cross-compiles Rust on the build machine instead of emulating it.

## [0.1.0] - 2026-12-14

First release.

### Added

- **Database:** LSM storage engine (write-ahead log with group commit, SSTables with bloom filters,
  size-tiered compaction, crash recovery), consistent hashing with virtual nodes, gossip
  membership with failure detection, replication with `one`/`quorum`/`all` consistency,
  hybrid logical clocks with last-write-wins, hinted handoff, read repair, Merkle-tree
  anti-entropy repair, streaming joins, decommission and dead-node removal.
- **Interfaces:** HTTP API, `tidedb` CLI with a load benchmark, Prometheus metrics.
- **Operations:** container image, docker compose stack with Prometheus alerts and a Grafana
  dashboard, Helm chart with safe scale-in, CI/CD pipeline with image scanning, a kind
  end-to-end test and a nightly chaos test.

[Unreleased]: https://github.com/andreibadescu/tidedb/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/andreibadescu/tidedb/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/andreibadescu/tidedb/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/andreibadescu/tidedb/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/andreibadescu/tidedb/releases/tag/v0.1.0
