# Proposal: paged scans by token range

## Why

A client can read a key only if it already knows the key. There is no way to list the keys
of a cluster, to export its data to another system, or to visit every key in a batch job:
`tidedb restore` reads keys back only because the backup lists them.

Records are stored in hash order (by token, then key), so a scan in key order would have to
ask every node and sort. A scan in token order fits the design: the ring already divides the
tokens into ranges, each with a known set of replicas, and every node can return its records of
a range in order. Walking the ring range by range, a page at a time, visits every key exactly
once without holding the whole cluster in memory, and a cursor in token space stays valid when
nodes join or leave.

## What changes

- **Storage engine.** `Engine::scan_page(lo, hi, after, limit)` returns up to `limit` records
  (the newest version of each key, deletes included) whose token is in `[lo, hi]`, starting
  after a given key, in `(token, key)` order. It reads at most `limit` records from the memtable
  and from each SSTable, so memory stays bounded however large the range is.
- **Peer API.** A replica answers `/internal/v1/scan` with one page of a token interval, cut at
  a record count and at about 4 MiB.
- **Client API.** `GET /v1/scan?cursor=&limit=&consistency=&values=` returns one page:
  `{"records": [{"key", "value", "timestamp"}], "next": CURSOR | null}`. The coordinator walks
  the ring's ranges in token order from the cursor, asks the number of replicas the consistency
  level needs for each range, keeps the newest version of every key and leaves deleted keys
  out. Values are base64 (they are arbitrary bytes); `values=false` lists keys only. `next` is
  `null` only when the end of the ring was reached. It needs the `read` role.
- **CLI.** `tidedb scan [--keys-only] [--limit N] [--cursor C] [--consistency CL]` follows the
  cursor to the end and prints one JSON line per key (or one key per line with `--keys-only`).
  If a page fails, it prints the cursor to resume from with `--cursor` and exits with code 1.
- **Metrics.** Scans are counted as `tidedb_requests_total{op="scan"}`, with latency, and
  replica scans as `tidedb_replica_requests_total{kind="scan"}`.
- Docs: the scan in docs/architecture.md (why token order, how pages from several replicas
  are merged), the API and CLI in the README, docs/testing.md, docs/operations.md (exporting
  every key), CHANGELOG.

## Who benefits

Anyone who needs every key: exports to files or other systems, migrations, batch jobs and
checks ("how many keys start with `user:`?"), with the same consistency levels as reads.

## Out of scope

- Ordered range queries (`user:100` to `user:200` in key order) and secondary indexes: they need
  data partitioned by key range, a different design.
- Splitting a scan across parallel workers by token bounds; the cursor format leaves room for it.
- Read repair during scans: anti-entropy repair already fixes replicas that differ, and a scan
  that wrote would make exports slower and change data.
- A point-in-time scan: writes that run during a scan may or may not be included (see the
  design).
