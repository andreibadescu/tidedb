# Design: backups and restore

## Context

A node stores its data in an LSM tree (`crates/tidedb-storage`): a write-ahead log and a
memtable for recent writes, and immutable SSTables listed in `MANIFEST`. Flushes add SSTables;
compaction writes a merged SSTable, saves the new manifest and deletes the inputs. Every key has
N replicas chosen by the ring, and for each key the version with the highest hybrid-logical-clock
timestamp wins. This change adds a way to copy a cluster's data out and back in.

## Decisions

### A node snapshot is a flush plus hard links

A *hard link* is a second name for the same file: both names point at the same data on disk,
and the data is freed only when the last name is removed. Because SSTables are never modified,
linking them is as good as copying them, takes no time and no space, and compaction deleting
the original name does not touch the snapshot's name.

`Engine::snapshot(dest)`:

1. refuses if `dest` exists (it creates `dest` with `create_dir`, which fails atomically);
2. takes the maintenance lock, which flushes and compactions also take, so the file list cannot
   change while it works;
3. flushes the memtable (the same code as a normal flush), so every write acknowledged before the
   call is in an SSTable;
4. hard-links every live SSTable into `dest/sst/` and writes `dest/MANIFEST` with their IDs,
   fsyncing the directory when fsync is on.

Writes are not blocked: they go to the new memtable after the freeze and are not in the
snapshot. The write-ahead log is not copied; after the flush it holds nothing older than the
snapshot. Snapshots live in `<data-dir>/snapshots/`, on the same file system as the SSTables (hard
links cannot cross file systems), outside `sst/`, where startup deletes unknown files. A
snapshot pins the disk space of files that compaction has since replaced, so the cluster
command deletes node snapshots once copied.

`tidedb_storage::snapshot::open_tables(dir)` opens a snapshot's SSTables read-only (no lock, no
recovery, every checksum verified as usual) and `merge_newest(tables)` exposes the k-way merge
compaction already uses: one record per key, the highest timestamp, in `(token, key)` order.

### What a cluster backup guarantees

Each node's snapshot is taken at its own moment, a few milliseconds apart, so a backup is not a
single point in time. It still holds every write acknowledged before `tidedb cluster snapshot`
started, at any consistency level: an acknowledged write is stored on at least one replica,
every member is snapshotted, and each snapshot holds everything its node acknowledged before
the request. That is why the command refuses to run with a member down (that member's
snapshot would be missing, and with it writes only it stored). Writes that run during the
command may or may not be included. Different nodes may hold different versions of a key;
the restore merges them by timestamp, exactly as read repair would.

Hints (writes a coordinator keeps for a replica that was down) are not copied: the write they
carry is also stored on the replicas that acknowledged it.

### Files go straight from the node to the destination

`tidedb cluster snapshot` asks every member for a snapshot concurrently (so they are close in
time), then copies one file at a time from each node's `GET /v1/admin/snapshots/{name}/{file}`
to the destination, computing the SHA-256 while streaming. Layout:

```text
DEST/NAME/backup.json            written last; a backup without it is incomplete
DEST/NAME/<node-id>/MANIFEST
DEST/NAME/<node-id>/sst/000042.sst
```

`backup.json` holds `format: 1`, the name, the creation time, the cluster name, the
replication factor, the TideDB version and, per node, its ID, client address and files (path,
bytes, sha256). Each node directory is a valid engine directory, which leaves room for a
file-level restore later.

Node snapshots are deleted at the end, after success or failure (`--keep` keeps them; the API
lists and deletes them). If the CLI is killed, the snapshots stay until deleted through the API.

### Object storage without an SDK

The S3 API is plain HTTP: `PUT` and `GET` of an object at `ENDPOINT/BUCKET/KEY` (path-style,
which every S3-compatible server accepts). Each request carries an AWS Signature Version 4: an
HMAC-SHA256 chain over the date, the region, the service and a canonical form of the request,
keyed with the secret. The CLI implements it in about a hundred lines with `ring` (already used
for tokens and TLS) and `reqwest`, instead of the AWS SDK and its hundreds of crates. A unit test
checks it against the example in the AWS documentation; an in-process S3 server in the tests
checks every request's signature, and `scripts/vm-check backup` runs against a real
S3-compatible server (VersityGW) that verifies signatures with its own code.

- Bodies streamed from a node are sent with `x-amz-content-sha256: UNSIGNED-PAYLOAD` and their
  `Content-Length` (S3 needs a length up front); `backup.json` and `GET`s sign the real payload
  hash. Integrity of streamed files is covered by the SHA-256 in `backup.json`, checked on
  restore.
- This needs reqwest's `stream` feature, which adds only `wasm-streams` (built for WebAssembly
  only) to `Cargo.lock`.
- One `PUT` is limited to 5 GiB by S3; a larger SSTable is refused before uploading.
  Multipart uploads are out of scope.
- The store gets its own HTTP client: the TideDB token is a default header of the node client
  and must never reach the store. HTTPS to the store verifies against the system roots plus
  `--ca-cert`; the runtime image now installs Debian's `ca-certificates` for that.
- Credentials come only from the standard AWS variables, and error messages show S3's error code
  and message, never a header.
- Existence of `NAME/backup.json` is checked with a `GET`: `404` means free; S3 answers `403`
  instead for a missing object when the credentials may not list the bucket, which the error
  message explains.

### Restore loads through the cluster

A restore could copy each node's snapshot into a new node with the same node ID, but only into a
cluster of the same size and replication factor. Loading through the API works for any target:

1. Read `backup.json`, fetch every file (from S3 into a temporary directory that is deleted
   afterwards; a local backup is read in place) and check its size and SHA-256. Nothing is
   loaded unless every file matches.
2. Open every node's SSTables and merge them all: one record per key, the newest version,
   tombstones included (they matter if the target already holds older data).
3. Send batches (up to 1,000 records or 4 MiB) to `POST /v1/admin/load` on the target node, four
   at a time.
4. Merge again and read every key back with `GET /v1/kv/{key}?consistency=quorum`, 32 at a time:
   a value must come back with the same bytes and `X-TideDB-Timestamp`; a tombstone must come
   back as `404`.

Memory stays small: the merge holds one record per open SSTable.

The load endpoint is the write path with a given record instead of a new timestamp: group the
batch by replica, send one `ReplicaWrite` per replica, count acknowledgements per record against
the consistency level, and keep hints for replicas that are down or fail. Before that, the
coordinator calls `hlc.observe` on every timestamp, as replicas already do; otherwise a node whose
clock is behind the old cluster's would give new writes lower timestamps than restored data, and
they would lose. Loading at `all` (the default) leaves every replica complete without waiting for
repair; `--consistency quorum` works when a node of the target is down, and repair finishes the
job.

### API details

- `POST /v1/admin/snapshots` answers `201` with `{node_id, name, created_ms, files: [{path,
  bytes}]}`; `snapshot.json` in the snapshot directory keeps the creation time and node ID.
- File paths are only those the snapshot lists (`MANIFEST`, `sst/NNNNNN.sst`), so a request cannot
  reach other files; names are checked against `[A-Za-z0-9._-]{1,64}` without a leading dot.
- `409 conflict` is a new error code, for a snapshot name that exists.
- Every new route needs the `admin` role: the authorization table already gives anything it does
  not list to `admin`.
- The load body limit is 16 MiB; the other routes keep 1 MiB.

## Risks and trade-offs

- **Disk pinned by forgotten snapshots.** A snapshot left behind (`--keep`, a killed CLI) keeps
  replaced SSTables on disk. The runbook shows how to list and delete them.
- **Restore cost.** Every key is sent once and read once through the API; for this project's data
  sizes that is minutes at most. A file-level restore would be faster for same-size clusters.
- **No point-in-time.** The backup is "everything acknowledged before it started, plus some of
  what ran during it". Stopping writes during the command gives an exact point.
