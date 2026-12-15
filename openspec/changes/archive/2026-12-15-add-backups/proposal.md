# Proposal: backups and restore

## Why

TideDB keeps N copies of every key, so it survives losing nodes, but nothing protects the data
from losing the cluster: a deleted namespace or volume, a bad upgrade, an operator mistake
(`DELETE` on the wrong keys is replicated faithfully), or moving to another cluster. Today the
only way to copy the data out is to read every key, and there is no command that lists them.

The storage engine makes backups cheap: SSTables never change once written, so a consistent
copy of a node is the list of its current SSTables plus the memtable. Flushing the memtable and
hard-linking the files into another directory takes milliseconds and no extra disk space, and
the snapshot stays valid while compaction deletes the originals.

## What changes

- **Node snapshots (storage engine).** `Engine::snapshot(dir)` flushes the memtable, then, while
  no flush or compaction can change the file list, hard-links every live SSTable into
  `dir/sst/` and writes `dir/MANIFEST`. The snapshot is a valid engine directory. The storage
  crate can also open the SSTables of a snapshot read-only and merge them, keeping the newest
  version of each key.
- **Snapshot API (admin role).** `POST /v1/admin/snapshots` (`{"name": ...}`) takes a snapshot
  in `<data-dir>/snapshots/<name>/`; `GET /v1/admin/snapshots` lists them with their files and
  sizes; `GET /v1/admin/snapshots/<name>/<file>` streams one file; `DELETE
  /v1/admin/snapshots/<name>` deletes one.
- **Load API (admin role).** `POST /v1/admin/load?consistency=` stores a batch of records
  (postcard-encoded) on their replicas *with their original timestamps*. The coordinator and
  the replicas move their clocks past the loaded timestamps, so later writes still win.
- **`tidedb cluster snapshot --to DEST`.** Checks that every member is up, snapshots every node
  under one name, copies each node's files to `DEST/<name>/<node-id>/`, records every file's
  size and SHA-256 in `DEST/<name>/backup.json` (written last, so a backup without it is
  incomplete), then deletes the node snapshots (`--keep` keeps them). `DEST` is a directory or
  `s3://bucket/prefix`.
- **Object storage.** The CLI speaks the S3 API (AWS Signature Version 4, path-style URLs) with
  the standard `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN` and
  `AWS_REGION` variables, and `--s3-endpoint` for other S3-compatible stores. Files stream from
  the node to the store without a local copy. The image gets Debian's CA certificates so the
  CLI in it can reach public object storage over HTTPS.
- **`tidedb restore --from SRC`.** Checks every file of the backup against its size and SHA-256,
  merges the snapshots of all nodes (newest version of each key, deletes included), loads the
  records into the target cluster at `all`, then reads every key back through the client API and
  compares value and timestamp. Any difference fails the command. `--verify-only` only compares;
  `--no-verify` only loads. The target can have a different number of nodes.
- Docs: a backup and restore runbook in docs/operations.md (including a Kubernetes Job), the
  new endpoints and commands in the README, docs/architecture.md (why snapshots are cheap),
  docs/testing.md, CHANGELOG. `scripts/vm-check backup` runs the whole flow from the image
  against a real S3-compatible server in the test VM.

## Who benefits

Anyone running TideDB: a cluster can be backed up while it serves traffic, the backup lives
outside the cluster, and a restore proves that every key came back.

## Out of scope

- Scheduling. A Kubernetes CronJob running the image's `tidedb cluster snapshot` is documented;
  snapshot scheduling in the operator could come later.
- Incremental backups (copying only SSTables the previous backup lacks), retention of old
  backups, and encryption by TideDB (use the bucket's server-side encryption).
- Restoring by copying files into new nodes' data directories. The snapshot directories are
  valid engine directories, so this could come later; loading through the API works for any
  target size and replication factor.
- S3 multipart uploads: one file is uploaded in one request, so a single SSTable can be at most
  5 GiB (the command refuses larger files before uploading).
