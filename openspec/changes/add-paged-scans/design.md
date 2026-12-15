# Design: paged scans by token range

## Context

Every key has a *token*, a 64-bit hash of the key. The ring divides the tokens into ranges, and
each range has N replicas (`Ring::ranges()`). A node stores its records sorted by `(token, key)`:
the memtable is a sorted map and every SSTable is sorted, so a node can return the records of a
token interval in order (`Engine::scan_range`, which repair uses). `scan_range` builds the whole
interval in memory, which is fine for repair's ranges but not for "every key in the cluster".

## Decisions

### Order: by token, then key

A scan returns keys in `(token, key)` order. To the user that order looks random, but it is the
order in which every node already stores data, so no node has to sort anything and the position
reached so far is just a token and a key. Key order would mean asking every node for its
smallest keys and merging, for every page.

### The cursor is a position in token space

A cursor means "continue at token T" or "continue at token T, after key K":

```text
00a3f2c4e5b6d7e8                    every key with token >= 0x00a3f2c4e5b6d7e8
00a3f2c4e5b6d7e8.757365723a3432     keys after "user:42" at that token, then larger tokens
```

It is lowercase hex: 16 digits of token, then optionally a dot and the key's bytes (at most
1 KiB of key, so at most 2,065 characters). It does not name nodes or ranges, so it stays valid
when nodes join, leave or are removed between pages: the next page recomputes the ring and
continues at the same position. Pages only move forward, so a key is returned at most once in a
whole scan. Anything else is refused with `400 invalid_request`.

### One page on one node: a bounded merge

`Engine::scan_page(lo, hi, after, limit, max_bytes)` returns the newest version of each key
whose token is in `[lo, hi]` and that comes after `(lo, after)`, in order, plus whether more
records follow. It is a k-way merge (the one compaction already uses, made generic over its
sources) of:

- the memtable and the immutable memtable, from the start position, at most `limit` records
  each (they are in memory already);
- each SSTable, read block by block from the block that holds the start position (found in the
  block index), stopping after `hi`.

The merge stops after `limit` records or once the records hold `max_bytes` (counting key and
value bytes). Memory is one block per SSTable plus the page. Deletes (tombstones) are included:
the coordinator needs them to know that a newer delete hides an older value on another replica.

### One page across replicas

The coordinator turns the ring into non-wrapping intervals `[lo, hi]` with their replicas
(a range that wraps past the largest token is split in two) and walks them in token order from
the cursor. For each interval:

1. It asks the replicas for a page from the current position, `limit` minus what the page holds
   already, and at most 4 MiB, the way a read asks: every live replica, and it waits for as many
   answers as the consistency level needs (`one`: 1, `quorum`: a majority, `all`: N). Too few
   live replicas gives `503 insufficient_replicas` naming the interval; the client retries the
   same cursor later or uses a lower level.
2. Each replica that answered "more follows" has only covered the interval up to its last
   record. The merged answer is only complete up to the smallest of those last records, so
   everything after it is dropped (it comes again in the next page). Without this rule, a
   replica cut short by the byte limit could hide a key that only it holds.
3. For every key it keeps the version with the highest timestamp, then drops tombstones from
   the answer.

The page ends when it holds `limit` records (tombstones included, so the work per page is
bounded), when a replica's answer was cut short, after 64 intervals, or at the end of the ring.
`next` is the position after the last record looked at, or after the last interval visited;
`null` only at the end of the ring. A page can therefore hold fewer than `limit` keys, or none,
while `next` is not `null`.

### What a scan guarantees

For each key, the page that covers it behaves like a read at the same consistency level: at
`quorum`, a write acknowledged at `quorum` before that page was requested is returned (or its
newer replacement is), and a key deleted that way is not returned. Different pages run at
different times, so a scan is not a point in time: keys written or deleted during a scan may or
may not appear. Each key appears at most once.

Scans do not repair replicas. A scan at `one` reads one replica per interval and can miss what
only others hold, exactly as a read at `one` can.

### API

```http
GET /v1/scan?cursor=C&limit=1000&consistency=quorum&values=true
```

```json
{"records": [{"key": "user:42", "value": "eyJuYW1lIjoiQWRhIn0=", "timestamp": "1797269597197.0.25151394"}],
 "next": "00a3f2c4e5b6d7e8.757365723a3432"}
```

- `limit` is 1 to 10,000 (default 1,000); `values=false` leaves `value` out.
- `key` is the key as a string. Keys written through the API are UTF-8 (they arrive in the URL
  path); a key that is not UTF-8 (only possible by loading crafted records) is returned as
  `key_base64` instead.
- `value` is base64 (standard alphabet, with padding), since values are arbitrary bytes. The
  `base64` crate is already in `Cargo.lock` through other crates; it becomes a pinned direct
  dependency of `tidedb-node`.
- The route needs the `read` role, like `GET /v1/kv/{key}`.
- The peer route `/internal/v1/scan` takes `{lo, hi, after, limit, max_bytes}` (postcard, like
  the other peer messages) and answers `{records, more}`. A replica refuses a limit above 10,000
  or more than 4 MiB.

### CLI

`tidedb scan` requests pages until `next` is `null`, printing as it goes, so its memory does not
grow with the cluster. Each key is one JSON line `{"key", "value", "timestamp"}`, the API's
record as it is; `--keys-only` asks with `values=false` and prints one key per line (a key that is
not UTF-8 is printed as `base64:` and its base64). If a page fails, the CLI prints the error
and `resume with --cursor C` to stderr and exits with code 1; the lines already printed are valid.

## Risks and trade-offs

- **Cost.** A full scan reads every key from a quorum of replicas, so it is about as expensive as
  reading every key once, plus one request per interval per replica (a three-node cluster has
  384 intervals). Exports should run at `one` or `quorum`, not `all`, and off-peak on large
  clusters.
- **Tombstone-heavy ranges.** A range holding mostly deletes gives pages with few keys; the CLI
  simply follows `next`.
- **Memory on the coordinator.** At most `limit` records and about 4 MiB per replica answer,
  plus the page itself.
