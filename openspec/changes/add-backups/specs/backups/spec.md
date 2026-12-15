# backups Specification

## Purpose

Copies the data of a whole cluster out of it, to a directory or to object storage, while it
serves traffic, and loads such a copy into a cluster, checking that every key came back.

## ADDED Requirements

### Requirement: Node snapshot endpoints
A node SHALL keep snapshots in `<data-dir>/snapshots/<name>/` and provide, for the `admin` role
only: `POST /v1/admin/snapshots` with `{"name": NAME}` (answers `201` with the node ID, name,
creation time and files with their sizes), `GET /v1/admin/snapshots` (the list),
`GET /v1/admin/snapshots/{name}/{file}` (one file, streamed) and `DELETE
/v1/admin/snapshots/{name}`. An unknown snapshot or file SHALL be answered with `404`.

#### Scenario: Node snapshot over the API
- **WHEN** an operator takes a snapshot named `nightly` on a node holding data, lists the snapshots, downloads every file of `nightly`, then deletes it
- **THEN** the creation answers `201` with the files, the listing shows `nightly` with the same files and sizes, each download has the listed size, and after the deletion the listing is empty and the directory is gone

#### Scenario: Snapshot endpoints need the admin role
- **WHEN** a node with token authentication receives a snapshot request with a `write` token
- **THEN** it answers `403`, and with an `admin` token the request succeeds

### Requirement: Snapshot names
Snapshot names SHALL be 1 to 64 characters from `A-Z a-z 0-9 . _ -`, not starting with a dot.
An invalid name SHALL be answered with `400 invalid_request` and an existing one with
`409 conflict`.

#### Scenario: Snapshot names are checked
- **WHEN** snapshots named `../x`, `.hidden` or with 65 characters are requested, or `nightly` twice
- **THEN** the invalid names are answered with `400 invalid_request` and the second `nightly` with `409 conflict`, and no directory is created outside `<data-dir>/snapshots/`

### Requirement: Loading records with their timestamps
`POST /v1/admin/load?consistency=LEVEL` (`admin` role) SHALL take a postcard-encoded list of
records of up to 16 MiB and store each on its replicas with its own timestamp, with the
consistency rules, hints and errors of a write. The coordinator and the replicas SHALL move
their clocks past the loaded timestamps.

#### Scenario: Loaded records keep their timestamps
- **WHEN** a record whose timestamp is one hour ahead of the node clocks is loaded at `all`, and afterwards the same key is written through the client API
- **THEN** every replica returns the loaded record with its timestamp before the write, and the later write gets a higher timestamp and is the value read afterwards

#### Scenario: Load needs the replicas
- **WHEN** records are loaded at `all` while one of their replicas is down
- **THEN** the answer is `503 insufficient_replicas`

### Requirement: Cluster snapshot
`tidedb cluster snapshot --to DEST [--name NAME]` SHALL snapshot every member under NAME
(default `tidedb-<UTC time>`), copy each member's files to `DEST/NAME/<node-id>/` and write
`DEST/NAME/backup.json` last, listing per node every file's path, size and SHA-256. Every write
acknowledged before the command started SHALL be in the backup.

#### Scenario: Cluster snapshot to a directory
- **WHEN** keys are written, overwritten and deleted in a three-node cluster, and `tidedb cluster snapshot --to DIR` runs while writes continue
- **THEN** it exits 0, `backup.json` lists three nodes whose files exist with the recorded sizes and SHA-256, every write acknowledged before the command started (the newest version of each key, deletes included) is in the merged snapshots, and no node keeps a snapshot

### Requirement: Cluster snapshot safety
The cluster snapshot SHALL refuse to start unless every member that has not left is `up`, and
SHALL refuse a NAME that already exists in DEST (in object storage: whose `NAME/backup.json`
exists). It SHALL delete the node snapshots afterwards, also when it failed, unless `--keep` is
given. Node IDs and file paths reported by the nodes SHALL be checked (a node ID is a UUID; a
file is `MANIFEST` or `sst/<digits>.sst`) before any file is written for them.

#### Scenario: Cluster snapshot refuses a down node
- **WHEN** one node of a three-node cluster is down and `tidedb cluster snapshot --to DIR` runs
- **THEN** it exits 1 naming the down node, no node has a snapshot and nothing is written to DIR

#### Scenario: Snapshot refuses crafted names from a node
- **WHEN** a node reports the node ID `../../escaped`, or a snapshot file `../../../escaped`, to `tidedb cluster snapshot --to DIR`
- **THEN** it exits 1 naming the invalid node ID or file, and nothing is written outside `DIR/NAME`

### Requirement: Object storage
DEST and SRC SHALL accept `s3://BUCKET/PREFIX`, using the S3 API with path-style URLs and AWS
Signature Version 4, credentials from `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` and
optionally `AWS_SESSION_TOKEN`, the region from `AWS_REGION` (default `us-east-1`) and the
endpoint from `--s3-endpoint` (`TIDEDB_S3_ENDPOINT`, default AWS), which SHALL be only
`http(s)://host[:port]`: a path, query, fragment or user name SHALL be refused.

#### Scenario: Signature matches the AWS example
- **WHEN** the signer signs the GET request of the AWS Signature Version 4 documentation example
- **THEN** the Authorization header equals the one in the documentation

#### Scenario: Missing credentials
- **WHEN** `tidedb cluster snapshot --to s3://backups/x` runs without `AWS_ACCESS_KEY_ID`
- **THEN** it exits 1 saying which variable is missing, before any node takes a snapshot

#### Scenario: Object storage endpoint is checked
- **WHEN** `--s3-endpoint` has a path, a query (`https://host/?x=1`), a fragment or a user name
- **THEN** it is refused as an invalid `--s3-endpoint`

### Requirement: Object storage transfers
Files SHALL stream from the node to the store without a local copy, and a file over 5 GiB SHALL
be refused before it is uploaded. Credentials SHALL never be printed or logged, and the node
token SHALL never be sent to the store.

#### Scenario: Cluster snapshot to object storage
- **WHEN** `tidedb cluster snapshot --to s3://backups/tidedb` runs against an S3-compatible server that checks every request's signature, and `tidedb restore --from s3://backups/tidedb/NAME` restores it into a new cluster
- **THEN** both exit 0, the server received only correctly signed requests and no TideDB token, `backup.json` was the last object written, and every key reads back

### Requirement: Restore
`tidedb restore --from SRC [--consistency LEVEL]` SHALL read `SRC/backup.json`, check every
file's size and SHA-256 before loading anything, merge the snapshots of all nodes keeping the
newest version of each key, and load the records, tombstones included, into the target node's
cluster at LEVEL (default `all`).

#### Scenario: Restore into a new cluster
- **WHEN** a backup of a three-node cluster is restored into a new four-node cluster
- **THEN** the command exits 0 after checking every key, and every key reads back from the new cluster with the value and timestamp it had when the backup was taken, and deleted keys are not found

#### Scenario: Damaged backup refused
- **WHEN** one SSTable of a backup is changed by one byte and the backup is restored
- **THEN** the command exits 1 naming the file and its SHA-256 mismatch, and no record is loaded

### Requirement: Restore reads only the backup
Before reading or downloading any file, the restore SHALL check every name in `backup.json`
that becomes a path: node IDs SHALL be unique UUIDs and file paths only `MANIFEST` or
`sst/<digits>.sst`, each listed once. In a backup directory a file SHALL resolve, symbolic links
included, to a file inside it. Every SSTable a node's `MANIFEST` names SHALL be listed in
`backup.json`.

#### Scenario: Crafted backup.json refused
- **WHEN** a `backup.json` in a directory or in object storage names a node `../victim`, an absolute path or `x/../../victim`, or a file `../../victim/MANIFEST`, an absolute path or `sst/sub/000001.sst`, or a node directory is a symbolic link out of the backup
- **THEN** the restore exits 1 naming the invalid name, having read no file outside the backup (no digest of it is printed), fetched nothing but `backup.json` and created no file or directory

#### Scenario: SSTable missing from backup.json refused
- **WHEN** the `MANIFEST` of a node names an SSTable that `backup.json` does not list
- **THEN** the restore exits 1 naming that SSTable, and nothing is loaded

### Requirement: Restore verification
After loading, the restore SHALL read every key back at `quorum`: a value SHALL come back with
its value and timestamp, a deleted key as not found. It SHALL exit 1 naming up to 10 differing
keys if any differ. `--verify-only` SHALL only compare and `--no-verify` SHALL only load.

#### Scenario: Verification finds changed keys
- **WHEN** after a restore one key is overwritten and another deleted in the target cluster, and `tidedb restore --from SRC --verify-only` runs
- **THEN** it exits 1, reporting 2 differing keys and naming both
