# scans Specification

## Purpose

Reads every key of a cluster in pages ordered by token, with a cursor that resumes the walk
after the last key returned, even when nodes join or leave between pages.

## Requirements

### Requirement: Paged scan API
`GET /v1/scan` SHALL return one page, `{"records": [...], "next": CURSOR | null}`, in
`(token, key)` order. Each record SHALL have `key` (`key_base64` if not UTF-8), `timestamp` and,
unless `values=false`, `value` in base64; deleted keys SHALL never appear. `next` SHALL be
`null` only at the end of the ring, and following it from no cursor SHALL return every key that
exists throughout the scan exactly once.

#### Scenario: Scan visits every key once
- **WHEN** a three-node cluster holds 1,000 keys of which 100 were deleted and a client follows `next` from no cursor with `limit=50`
- **THEN** the pages return each of the 900 live keys exactly once, with the value and timestamp a read returns, in strictly increasing `(token, key)` order, no deleted key, and the last page has `next: null`

#### Scenario: Keys without values
- **WHEN** a client scans with `values=false`
- **THEN** every record has `key` and `timestamp` and no `value`

### Requirement: Scan page limits
A page SHALL hold at most `limit` records (1 to 10,000, default 1,000) and about 4 MiB of
values; a single record larger than that SHALL be returned alone in its page, so a page exceeds
4 MiB by at most one record. A cursor that is not 16 lowercase hex digits, optionally followed
by a dot and an even number of lowercase hex digits (at most 2,048), or a limit outside 1 to
10,000, SHALL get `400` with code `invalid_request`.

#### Scenario: Invalid scan parameters
- **WHEN** a client scans with a malformed cursor, `limit=0`, `limit=10001` or an unknown consistency level
- **THEN** each request gets `400` with code `invalid_request`

### Requirement: Scan pages merge replicas
For each token interval, the coordinator SHALL ask as many replicas as the consistency level
requires (at `local_quorum`, only replicas in its own region) and return the version with the
highest timestamp of each key they hold. A replica's answer that was cut short (by its record
or byte limit) SHALL only count up to its last record: the page SHALL end there and SHALL NOT
return keys after it from other replicas. Scans SHALL NOT write to replicas.

#### Scenario: Scan at all returns the newest version
- **WHEN** one replica of some keys holds newer versions or deletes the others lack, and a client scans at `all`
- **THEN** the scan returns the newer versions and leaves the deleted keys out

#### Scenario: Short replica answer hides no key
- **WHEN** keys with large values exist only on one replica, keys with small values on another, and a client scans at `all` with pages cut by the byte limit
- **THEN** every key is returned exactly once

#### Scenario: Scan at local quorum with a region down
- **WHEN** every `us` node is down in a cluster with three nodes in `eu` and three in `us` and replication factor 3, and a client scans through an `eu` node
- **THEN** the scan at `local_quorum` returns every key, and the scan at `quorum` gets `503 insufficient_replicas`

### Requirement: Scans need their replicas
A page SHALL fail with `503` and code `insufficient_replicas` when fewer replicas of an interval
answer than the consistency level requires, and the same cursor SHALL work again once enough
replicas are back.

#### Scenario: Scan with a replica down
- **WHEN** one node of three is down and a client scans at `all`, then at `quorum`
- **THEN** the scan at `all` gets `503 insufficient_replicas`, the scan at `quorum` returns every key, and after the node returns the cursor that failed at `all` works

### Requirement: Cursors survive topology changes
A cursor SHALL name only a position in token space, so that a scan resumed after nodes joined
or left continues where it stopped.

#### Scenario: Resume after a node joins
- **WHEN** a client scans half of a three-node cluster's keys, a fourth node joins and finishes streaming, and the client continues with the last `next`
- **THEN** the whole scan returns every key exactly once
