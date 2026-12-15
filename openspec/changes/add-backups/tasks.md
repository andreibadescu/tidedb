# Tasks

## 1. Storage engine

- [ ] 1.1 Add `Engine::snapshot(dest)` (flush, hard links, MANIFEST under the maintenance lock), `snapshot::open_tables(dir)` and `merge_newest(tables)`; verify with unit tests of a snapshot with memtable data and tombstones (same inode), of a snapshot that outlives compaction, of an existing destination and of merging two snapshots, each broken once (no flush; symbolic links instead of hard links) to confirm a test fails

## 2. Node

- [ ] 2.1 Add the snapshot endpoints (create, list, file download streamed, delete) with name and file checks and the `409 conflict` error; verify with HTTP tests on a node, including invalid names and the admin role
- [ ] 2.2 Add `POST /v1/admin/load` (batch by replica, per-record acknowledgements, hints, clock observed on the coordinator); verify with cluster tests of timestamps ahead of the clocks and of a down replica at `all`, broken once (no `observe` on the coordinator) to confirm the later-write test fails

## 3. CLI

- [ ] 3.1 Add the S3 client (SigV4, path-style PUT/GET, streaming upload, size limit, its own HTTP client) with a unit test against the AWS documentation example
- [ ] 3.2 Add `tidedb cluster snapshot --to DIR|s3://` and `tidedb restore --from DIR|s3://` (`--verify-only`, `--no-verify`); verify with CLI tests on in-process clusters: snapshot under writes, down node, missing credentials, restore into a four-node cluster, damaged backup, changed keys, and an in-process S3 server that checks signatures and tokens

## 4. Image and test VM

- [ ] 4.1 Install `ca-certificates` in the runtime image; verify with `scripts/check-image.sh`
- [ ] 4.2 Add `scripts/check-backup.sh` and `scripts/vm-check backup`: a three-node cluster from the image, a cluster snapshot to VersityGW, a restore into a new four-node cluster; verify in the test VM

## 5. Documentation

- [ ] 5.1 Update docs/operations.md (backup and restore runbook, Kubernetes Job), docs/architecture.md, docs/testing.md, docs/deployment.md, README, CHANGELOG, AGENTS.md and CONTRIBUTING.md

## Evidence
