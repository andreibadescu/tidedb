# Benchmarks

Measured numbers, not promises. All figures come from one run on 2026-12-14. They are
indicative: a laptop running three nodes and the load generator at once, so the nodes compete
with each other and the client for CPU and disk.

## Machine

| | |
|---|---|
| CPU | Apple M4 Pro, 14 cores |
| Memory | 24 GiB |
| Disk | internal SSD (Apple Fabric) |
| OS | macOS 27.2.1 |
| Build | `cargo build --release`, Rust 1.100.0 |

On macOS, Rust's `sync_data` uses `F_FULLFSYNC`, which also flushes the drive's own cache. It
is much slower than `fsync` on a typical Linux server, so the durable-write numbers below are
pessimistic.

## Storage engine (one node, no network)

```bash
scripts/dev cargo run --release -p tidedb-storage --example storage_bench -- --records N --threads T --sync MODE
```

Values are 100 bytes. Reads are random keys from the written set.

| WAL sync mode | Writer threads | Records | Writes/s | Random reads/s |
|---|---|---|---|---|
| `always` (fsync before every ack) | 8 | 20,000 | 1,033 | 1,291,103 (all in memtable) |
| `always` | 64 | 50,000 | 11,019 | 358,068 |
| `interval` (fsync every 100 ms) | 8 | 500,000 | 264,240 | 203,182 (2 SSTables after 17 flushes, 5 compactions) |
| off (`--unsafe-no-fsync`) | 8 | 500,000 | 331,876 | 200,161 |

**What it shows:**

- **Group commit works.** With `always`, every write waits for an fsync of a few milliseconds.
  8 writers share each fsync, giving about 1,000 writes/s. With 64 writers, each fsync covers
  more writes, giving about 11,000 writes/s on the same disk.
- **Fsync is the cost of durability.** Syncing every 100 ms instead is about 250 times faster,
  at the price of losing up to 100 ms of writes in a power cut. A process crash still loses
  nothing, because the data is already in the OS cache.
- **Reads stay fast after flushes and compactions** (about 200,000/s from SSTables). Bloom
  filters skip most files: 93,085 of the table checks in the 500,000-record run were skipped
  without touching disk.

## Cluster (3 nodes, N = 3, over HTTP)

```bash
scripts/cluster.sh up
tidedb bench --ops 20000 --concurrency 64 --write-ratio 1.0 --keys 10000 -c quorum \
  --nodes 127.0.0.1:7070,127.0.0.1:7080,127.0.0.1:7090
```

Requests are spread over all three nodes. Each write is replicated to all three replicas;
the consistency level decides how many must confirm. Values are 100 bytes, keyspace 10,000
keys, 64 concurrent clients.

**Default, durable (`--wal-sync always`):**

| Workload | Consistency | Ops/s | p50 | p95 | p99 | Errors |
|---|---|---|---|---|---|---|
| 100% writes | `one` | 4,312 | 15.0 ms | 18.3 ms | 21.0 ms | 0 |
| 100% writes | `quorum` | 3,452 | 18.3 ms | 22.8 ms | 27.7 ms | 0 |
| 100% writes | `all` | 2,869 | 22.1 ms | 28.2 ms | 33.5 ms | 0 |
| 100% reads | `one` | 49,106 | 1.01 ms | 3.20 ms | 4.64 ms | 0 |
| 100% reads | `quorum` | 48,964 | 1.22 ms | 2.34 ms | 3.15 ms | 0 |
| 100% reads | `all` | 47,805 | 1.27 ms | 2.06 ms | 2.80 ms | 0 |
| 50/50 | `quorum` | 7,161 | 2.02 ms | 19.8 ms | 22.7 ms | 0 |

**With `--wal-sync interval`** (fsync every 100 ms):

| Workload | Consistency | Ops/s | p50 | p95 | p99 | Errors |
|---|---|---|---|---|---|---|
| 100% writes | `one` | 27,160 | 1.76 ms | 6.16 ms | 9.11 ms | 0 |
| 100% writes | `quorum` | 20,136 | 2.81 ms | 6.38 ms | 10.46 ms | 0 |
| 100% writes | `all` | 19,332 | 2.88 ms | 6.68 ms | 10.97 ms | 0 |
| 50/50 | `quorum` | 22,606 | 2.39 ms | 6.39 ms | 9.55 ms | 0 |

**What it shows:**

- **Durable writes are bounded by fsync.** Even `one` waits for one replica's fsync, about
  15 ms p50 on this disk. Each extra replica the client waits for adds a little latency,
  because the client then waits for the slowest of 2 or 3 fsyncs.
- **Reads cost about the same at every level.** The coordinator always asks every live
  replica in parallel, which also lets read repair compare versions. `quorum` and `all` only
  wait for more answers that are arriving anyway, so their tail latency is even a bit lower
  than `one` in this run.
- **Relaxing durability multiplies write throughput** (about 3,400 to about 20,000 ops/s at
  quorum). Whether that is acceptable is a business decision. That is why it is a setting,
  not a default.

## Reproduce

The numbers above were measured natively on macOS before development moved into the
container. Run the commands in a development container shell (`scripts/dev`); there they run on
Linux in a VM with 2 CPUs and without `F_FULLFSYNC`, so expect different numbers.

```bash
cargo build --release -p tidedb-node -p tidedb-cli
cargo run --release -p tidedb-storage --example storage_bench -- --records 500000 --sync interval
scripts/cluster.sh up            # or: TIDEDB_EXTRA_ARGS="--wal-sync interval" scripts/cluster.sh up
"$CARGO_TARGET_DIR/release/tidedb" bench --ops 50000 --concurrency 64 --write-ratio 0.5 \
  --nodes 127.0.0.1:7070,127.0.0.1:7080,127.0.0.1:7090
scripts/cluster.sh clean
```
