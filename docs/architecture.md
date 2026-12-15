# TideDB architecture

This guide explains how TideDB works and why it is built this way. It assumes no database
background. Each section starts with the idea in plain words, then shows how TideDB
implements it and what the trade-off is.

## The big picture

TideDB is a **key-value store**: you `put` a value under a key, `get` it back and `delete`
it, like a dictionary that lives on several machines. It is **distributed**: data is spread
over a cluster of nodes and copied to several of them, so the cluster keeps working when
machines fail.

```
                    clients (curl, the tidedb CLI, applications)
                                    │  HTTP  :7070
          ┌─────────────────────────┼─────────────────────────┐
          ▼                         ▼                         ▼
   ┌─────────────┐           ┌─────────────┐           ┌─────────────┐
   │   node A    │◄─────────►│   node B    │◄─────────►│   node C    │
   │             │  peer API │             │  peer API │             │
   │ coordinator │   :7071   │ coordinator │   :7071   │ coordinator │
   │ gossip      │  gossip,  │ gossip      │           │ gossip      │
   │ hints       │  replicas,│ hints       │           │ hints       │
   │ repair      │  repair   │ repair      │           │ repair      │
   │ ┌─────────┐ │           │ ┌─────────┐ │           │ ┌─────────┐ │
   │ │ storage │ │           │ │ storage │ │           │ │ storage │ │
   │ │  (LSM)  │ │           │ │  (LSM)  │ │           │ │  (LSM)  │ │
   │ └─────────┘ │           │ └─────────┘ │           │ └─────────┘ │
   └─────────────┘           └─────────────┘           └─────────────┘
```

Every node runs the same program, and no node is in charge. A request can go to any node,
which then acts as **coordinator** for it: it works out which nodes hold the key and talks
to them.

| Layer | Question it answers | Section |
|---|---|---|
| Timestamps | Which of two writes to the same key is newer? | [Timestamps](#timestamps-and-last-write-wins) |
| Storage engine | How does one node store data safely and quickly? | [Storage](#storage-engine-one-node) |
| Partitioning | Which nodes store a given key? | [Partitioning](#partitioning-which-nodes-store-a-key) |
| Membership | Which nodes are in the cluster, and which are alive? | [Membership](#membership-who-is-in-the-cluster) |
| Replication | How are copies kept, and how many must answer? | [Replication](#replication-keeping-n-copies) |
| Hinted handoff | What happens to writes for a node that is down? | [Hinted handoff](#hinted-handoff) |
| Anti-entropy | How do copies that drifted apart get fixed? | [Anti-entropy](#anti-entropy-repair) |
| TLS | Who may talk to a node, and who can read the traffic? | [TLS](#tls-encryption-and-who-may-join) |
| Authentication | Which clients may read, write or run admin operations? | [Authentication](#authentication-who-may-do-what) |

The code follows the same split:

| Crate | Contents |
|---|---|
| `tidedb-types` | timestamps, the hybrid logical clock, records, consistency levels, API bodies |
| `tidedb-storage` | the single-node storage engine |
| `tidedb-node` | membership, partitioning, replication, hints, repair, HTTP APIs, the `tidedb-server` binary |
| `tidedb-cli` | the `tidedb` command-line client and benchmark |

## Timestamps and last-write-wins

**The problem.** With no single master, two clients can write the same key at the same
moment through different nodes. The replicas may receive the two writes in different orders.
They need a rule that every node applies the same way, so they all end up holding the same
value.

**The rule: last write wins (LWW).** Every write carries a timestamp, and every node keeps
the version with the highest timestamp. Cassandra and DynamoDB use this rule.

**Why not plain wall-clock time?** Server clocks drift, and NTP can step a clock backwards.
A node whose clock jumped back a minute would stamp new writes as older than writes it
made a minute ago, and those new writes would lose.

**Hybrid logical clocks (HLC).** TideDB stamps writes with a hybrid logical clock: wall-clock
time plus a counter.

- If the wall clock has moved forward, use it and reset the counter.
- If it has not (same millisecond, or the clock went backwards), keep the last time and add
  one to the counter.
- When a node receives a timestamp from another node that is ahead of its own clock, it moves
  its clock forward to that timestamp. Anything it stamps afterwards is newer.

A timestamp has three parts, compared in order:

```
1765720000000 . 3 . 88123
└─ wall ms ─┘  │   └─ node tiebreak (from the node ID), so two writes never tie
         logical counter
```

This is the text form you see in API responses and the `X-TideDB-Timestamp` header.

**What this guarantees:**

- Timestamps issued by one node always increase, even if its system clock goes backwards.
- If node B stored a write from node A and then stamps an overwrite of the same key, B's
  overwrite is newer, even if B's wall clock is behind A's.
- Every replica picks the same winner, so replicas converge.

**What it does not guarantee (the trade-off):**

- If two clients write the same key at truly the same time, one write silently wins and the
  other is lost. Systems such as Riak use *vector clocks* to detect this and return both
  values ("siblings") for the application to merge. That is more powerful but pushes
  complexity onto every client. LWW keeps the API simple.
- A node whose clock is far ahead can make its writes win for a while. TideDB accepts such
  timestamps, because rejecting them would break replication, but logs a warning when one is
  more than `max_clock_drift` (60 s) ahead. Run NTP on every node.

Code: `crates/tidedb-types/src/hlc.rs` and `timestamp.rs`.

## Storage engine (one node)

**The problem.** A database must not lose a write it has confirmed, even if the power goes out
a millisecond later, and it must stay fast. Disks are slow at writing to random places in a
file and fast at appending to the end.

**The idea: a log-structured merge tree (LSM tree).** TideDB never edits a data file in place.
Cassandra, RocksDB, LevelDB and ScyllaDB all use this design.

```
 put(k, v, ts)
     │
     ├──► 1. append to the write-ahead log (WAL) on disk ──► fsync ──► acknowledge
     │
     └──► 2. insert into the memtable (sorted, in memory)
                    │  when it reaches 4 MiB
                    ▼
            3. write it out as an SSTable (sorted, immutable file); delete that WAL segment
                    │  when 4 SSTables of similar size exist
                    ▼
            4. compaction merges them into one bigger SSTable
```

### Write-ahead log: surviving a crash

The memtable lives in RAM and disappears if the process dies. The write-ahead log is the
safety net: every write is appended to it before it is acknowledged. On restart the node
replays the log to rebuild the memtable.

- **Torn writes.** If the power fails halfway through an append, the last record is cut short.
  Each record is framed as `length | CRC32 checksum | data`. On replay, the first record that
  is too short or fails its checksum marks the end of the log, and everything before it is
  recovered.
- **`fsync`.** Writing a file normally only reaches the operating system's cache. `fsync`
  forces the data onto the disk. Only then does it survive a power cut. On macOS TideDB gets
  the stronger `F_FULLFSYNC` (Rust's `sync_data` uses it), which also flushes the drive's own
  cache and takes a few milliseconds.
- **Group commit.** At a few milliseconds per fsync, one fsync per write would cap a node at a
  few hundred writes per second. Instead, one writer thread takes every write that is waiting,
  appends them all, fsyncs once and acknowledges them all. In `docs/benchmarks.md`, 8
  concurrent writers reach about 1,000 durable writes/s, and 64 writers about 11,000 on the
  same disk.
- **Sync modes.** `--wal-sync always` (default) fsyncs before acknowledging. `--wal-sync
  interval` fsyncs every 100 ms instead. A process crash still loses nothing, because the data
  is in the OS cache, but a power cut can lose the last interval. That is the same trade-off
  as Cassandra's `commitlog_sync: periodic`.

### Memtable and SSTables: sorted data

The **memtable** is a sorted map in memory. When it holds about 4 MiB, it is frozen. A fresh
memtable takes new writes, so writes never stop. The frozen one is written to disk as an
**SSTable** ("sorted string table"), and the log segment that covered it is deleted.

An SSTable is never modified after it is written. Its layout:

```
[data block]*     ~4 KiB of sorted records each, with a CRC32
[index]           first key of every data block and where the block starts
[bloom filter]    "is this key possibly in this file?"
[meta]            record count, smallest/largest token, oldest/newest timestamp
[footer]          where each section starts, format version, checksum, magic number
```

- **Sorted by token, not by key.** Records are ordered by `(token, key)`, where
  `token = xxh3_64(key)` is the key's position on the hash ring (see Partitioning). The
  cluster moves and repairs data one ring range at a time, and with this order a range is one
  sequential read. Cassandra does the same. The cost is that there is no "list keys in
  alphabetical order", which TideDB does not offer.
- **Finding a key** reads one 4 KiB block. A binary search over the in-memory index picks the
  block, and the block is scanned.
- **Atomic files.** Files are written under a `.tmp` name, fsynced and then renamed. A rename
  is atomic, so a crash leaves either no file or a complete file. The list of live SSTables
  is kept in a small `MANIFEST` file, replaced the same way. Files not listed in it are
  leftovers from a crash and are deleted at startup. The node's own small files, `node.json`
  (its identity) and `members.json` (the members it knows), are replaced the same way, with
  the directory fsynced after the rename so the rename itself survives a power loss.
- **Corruption.** Every checksum is verified when a file is opened. A damaged file stops the
  node from starting, with an error naming the file, instead of serving wrong data.

### Bloom filters: skipping files

A read may need to check the memtable and several SSTables. A **bloom filter** is a small bit
array per file that answers "definitely not here" or "maybe here". Adding a key sets 7 bits
chosen by hashing the key. A lookup checks those 7 bits, and if any is 0 the key was never
added. With about 10 bits per key, "maybe" is wrong about 1% of the time. Most files that do
not hold a key are skipped without reading them. A unit test measures the false-positive rate
on 100,000 keys, and an engine test checks that missing keys rarely read a data block.

### Reads: highest timestamp wins

Replicas receive writes out of order (hints and repair deliver old writes late). So "the
newest file wins" would be wrong. A read checks every place the key might be and keeps the
version with the highest timestamp. To stay fast, it skips any file whose bloom filter says
no, or whose newest timestamp is older than the best version already found.

### Deletes: tombstones

Deleting a key writes a **tombstone**: a record that says "deleted at timestamp T". It hides
every older version. If the data were simply erased, a replica that missed the delete could
later hand the old value back through repair, and the key would "come back from the dead".

### Compaction: cleaning up

Every flush adds a file, and reads get slower as files pile up. **Compaction** merges files.
It streams them together in sorted order (a k-way merge) and keeps only the newest version of
each key.

- **Size-tiered** (Cassandra's default): when 4 or more files of similar size exist (within
  2x of each other), merge them. Files under 1 MiB count as 1 MiB, so small ones group
  together. The alternative, *leveled* compaction (RocksDB's default), reads faster but
  rewrites data more often and is more complex.
- **Purging tombstones.** A tombstone cannot be kept forever, or deleted data would fill the
  disk. Once it is older than the **grace period** (`--gc-grace-secs`, default 10 days), it
  is dropped, together with the value it hid. There is one safety rule: if a file *outside*
  this compaction might still hold an older value for the key (checked with its bloom filter),
  the tombstone stays. Otherwise dropping it would bring that older value back.
- **The operating rule behind the grace period.** Every replica must receive the delete
  (through hints or repair) within the grace period. A node that was down for longer must have
  its data wiped before it rejoins. See `docs/operations.md`.

### Snapshots: a backup for free

A backup of one node must be consistent: if it copied the files while compaction was replacing
them, it could get a merged file and also the files it came from, or neither. Because SSTables
never change once written, a consistent copy is just "the current list of SSTables, plus the
memtable":

1. Flush the memtable, so every acknowledged write is in an SSTable.
2. While no flush or compaction may change the list (they share one lock), create a **hard link**
   to every live SSTable in the snapshot directory, and write the list as the snapshot's
   `MANIFEST`. A hard link is a second name for the same file on disk. It costs no copy and no
   space, and when compaction later deletes the original name, the data stays until the
   snapshot's name is deleted too.

Writes continue during all of this; they go to the new memtable and are not in the snapshot. The
snapshot directory is itself a valid data directory. For a restore, the storage crate opens the
SSTables of several snapshots and merges them with the same k-way merge compaction uses, keeping
the newest version of each key. See [Backups and restore](#backups-and-restore).

### How it is tested

- Unit tests for each piece: WAL torn and corrupt tails, SSTable round trip and corruption
  detection, bloom filter accuracy, compaction and tombstone purging.
- A **model-based property test** (`crates/tidedb-storage/tests/model.rs`). It runs 256
  random sequences of puts, deletes, flushes, compactions, clean restarts and simulated
  crashes against both the engine and a plain in-memory map, and they must agree after every
  step. With the tombstone safety rule deliberately disabled, the test fails, which shows it
  can catch that bug.
- A micro-benchmark: `scripts/dev cargo run --release -p tidedb-storage --example storage_bench`.

Code: `crates/tidedb-storage/src/`.

## Partitioning: which nodes store a key

**The problem.** With several nodes, every node must be able to work out on its own which
nodes hold a given key, and adding or removing a node should move as little data as possible.

**Why not `hash(key) % number_of_nodes`?** It spreads keys evenly, but when the number of
nodes changes from 4 to 5, almost every key maps to a different node. Nearly the whole
dataset would have to move.

**Consistent hashing.** Picture the output of a 64-bit hash function as a clock face, from 0
round to 2^64 − 1 and back to 0.

```
                      0
              B  ●         ● A
           A ●                ● C        ● = a token (a node's marker on the ring)
          C ●     key ✕ ─┐     ● B       ✕ = hash of a key
           B ●           └───► ● A  ◄── the key belongs to A (first marker clockwise),
              C  ●         ● B            then the next distinct nodes: B, then C
                     2^63
```

- Each node places **tokens** (markers) on the ring. A token is `xxh3_64(node_id, i)`, so
  tokens depend only on the node ID and stay the same across restarts.
- A key's position is `xxh3_64(key)`, its **token**.
- The key is stored on the first **N distinct nodes** found walking clockwise from its
  position (N = replication factor, default 3). The first is the **primary**. This list is
  the key's **replica list**.
- When a node joins, it only takes over the arcs just before its own tokens. Every other key
  keeps its replica list.

**Virtual nodes.** With one token per node, the arcs would be very uneven: one node could get
half the ring. So each node places many tokens (`--vnodes`, default 128) and owns many small
arcs. The random variation evens out: a node's share varies by roughly ±9% (about 1/√128).

Measured by the tests in `crates/tidedb-node/src/ring.rs`:

| Check | Result |
|---|---|
| 100,000 random keys on 5 nodes: primary keys per node | 18,413 – 21,961 (ideal 20,000; required 14,000 – 26,000) |
| Worst deviation from the average share, 60 random clusters of 3, 5 and 10 nodes | 25.8% (required under 30%) |
| Adding a 5th node to 4 (N = 3): keys whose replica list changed | 60.9% (ideal 3/5 = 60%), every one now including the new node |

**Small clusters.** If there are fewer nodes than N, every node holds every key. Consistency
levels count against the real number of replicas, so a single-node cluster accepts `quorum`
writes.

**Settings must match.** Every node must use the same `--replication-factor` and `--vnodes`,
or they would disagree about where keys live. A node with different values is refused when
it tries to join.

**Zones: copies in different failure domains.** Nodes in the same rack or cloud availability
zone can fail together (one power supply, one network). If two of a key's three copies sit in
that zone, losing it loses `quorum` for the key. So each node can name its zone (`--zone`), and
the walk round the ring changes slightly:

1. Walking clockwise from the key, take a node only if its zone holds no copy yet. Stop at N
   nodes, or when every zone holds a copy.
2. If fewer than N were taken (fewer zones than copies), walk again from the key and take the
   next nodes not taken yet.

```
  ring order from the key:  A(z1)  B(z1)  C(z2)  D(z1)  E(z3)
  without zones:            A, B, C           (the first 3 distinct nodes)
  with zones:               A, C, E           (one per zone; B and D are skipped)
```

The first node clockwise is always taken, so each node's primary share stays the same. Nodes
without a zone count as one zone: then step 1 takes only the first node and step 2 the next
ones, which is exactly the placement without zones, so a cluster without zones keeps its data
where it is. Adding or removing a node still replaces at most one copy of any key (a property
test checks it on random clusters with zones), so a join or leave never leaves more than one
copy of a key without its data while it streams.

Copies follow zones, not nodes: with three zones of 1, 1 and 2 nodes, each single node holds a
copy of every key. Zones should have the same number of nodes. A node's zone is stored in
`node.json` and never changes, because moving a node between zones would change the copies of
many keys at once without streaming them.

**Zones in gossip, without breaking older nodes.** Node-to-node messages are postcard: fields
written one after the other, without names. A new field in the middle of a member's entry would
make the message unreadable for a node of version 0.2 during a rolling upgrade. So the zones (and
regions, below) travel in one list at the very end of each gossip and join message
(`locations[i]` belongs to the i-th member). A 0.2 node stops reading before it; a message from
a 0.2 node simply ends earlier, which reads as "no zones". A node keeps a member's zone once it
knows it, so a newer heartbeat relayed by a 0.2 node cannot erase it.

**Regions: a full set of copies in each place.** A region is a place far from the others (a
data centre, a cloud region), with its own zones. Each region gets its own number of copies:
`--replication-factor 3` means three in every region, `eu=3,us=2` three in `eu`, two in `us` and
none elsewhere. The walk above runs once per region, looking only at that region's nodes:

```text
  ring (clockwise from the key):  A(eu,a)  B(us,a)  C(eu,a)  D(eu,b)  E(us,b)  F(eu,c)
  replication eu=3,us=2:          eu: A, D, F (one per zone)   us: B, E
  replica list:                   A, D, F, B, E   (eu first: its first copy came first)
```

Each region's copies come together in the list, the regions in the order the walk met their
first copy, so the first node clockwise stays the primary. A node joining or leaving one region
never changes which nodes of another region hold a key, and inside its region the zone walk
moves at most one copy (a property test checks both on random clusters with regions). Nodes
without a region count as one region, so a cluster without regions places keys exactly as the
zone walk does. Zones and regions travel together at the end of the gossip and join messages
(`locations[i] = {zone, region}`), and the join request also carries the replication setting so
a seed can refuse a node whose setting differs. A message that ends before these fields comes
from a 0.2 node; while zones or regions are in use, a node warns about that at most once a
minute, because a 0.2 node places keys without them.

**Trade-off.** More virtual nodes give better balance, but there are more ranges to compare
during repair, and gossip messages get bigger (each node's tokens are gossiped).
Cassandra lowered its default from 256 to 16 by placing tokens smartly instead of randomly.
TideDB keeps random placement with 128 tokens, because it is simple and the balance is
measurable.

Code: `crates/tidedb-node/src/ring.rs`.

## Membership: who is in the cluster

**The problem.** Every node needs the same answer to "which nodes are in the cluster and
where are their tokens?". It also needs its own answer to "which of them are alive right
now?". There is no central server to ask, because that server would be a single point of
failure.

### Joining through seeds

A new node is started with `--seeds`: the peer addresses of one or more existing nodes. It
sends a **join request** to a seed. The seed checks that the cluster name, replication factor
and virtual-node count match, and refuses the node otherwise, logging both values. If they
match, the seed replies with everything it knows about the cluster.

A node is **its own seed** when `--seeds` is empty or contains its own address. If no other
seed answers, it starts a new cluster on its own. A node that is not a seed keeps retrying
and stays *not ready* until a seed answers.

**Remembering the members.** Each node keeps the members it knows, with their zones and regions,
in `members.json` in its data directory, rewritten whenever a member joins, leaves, restarts,
moves to another address or has its zone or region learned. On
start, before it asks any seed, the node adds those members to its view. This matters most for
a seed that restarts with no other seed to ask (pod 0 in the Helm chart): without the file it
would know only itself and, for the seconds until a peer gossips to it, coordinate requests
with a ring of one node, where a `quorum` write is acknowledged by that node alone. With the
file it starts with the ring it had, writes to the real replicas, and its first gossip round
reaches the other members. What it loads is treated like any gossip: newer states replace it,
and members that send no heartbeat are marked down after the failure timeout. The file is
written to a temporary file that is forced to disk and then renamed (like the storage engine's
manifest), so a power loss leaves the old list or the new one; a file that cannot be parsed, or
that lists a member twice or a member without tokens, is logged and ignored.

### Gossip: spreading news like a rumour

Every second (`--gossip-interval-ms`), each node:

1. Increases its own **heartbeat** counter.
2. Sends its whole view of the cluster to one random live peer. The peer merges it and
   replies with its own view, so both learn from one exchange ("push-pull").
3. Sometimes also contacts a node it thinks is down, to notice when it comes back, and a seed,
   which reconnects groups of nodes that lost track of each other.

News reaches every node in about log₂(N) rounds, so a node can learn about a peer without ever
talking to it directly. A test checks exactly that.

Each node's entry in the view has a **generation** (incremented on every restart and stored
in `node.json`) and a **version** (incremented on every heartbeat and state change). When two
views disagree about a node, the entry with the higher `(generation, version)` wins. Fresh
news always replaces stale rumours, and after a restart the node's new generation, including
a new address, wins over everything said about its previous run. Every member owns at least
one ring position, so an entry without any (a damaged message) is ignored rather than merged.

### Failure detection: deciding locally

A node marks a peer **down** when it has not seen that peer's heartbeat increase for
`--failure-timeout-ms` (5 s). It marks it **up** again as soon as a newer heartbeat arrives.

- **`down` is never gossiped.** Each node decides for itself. If "down" were gossiped, one
  node with a bad network link could convince the whole cluster that a healthy peer died.
- **A down node keeps its ring positions.** Most failures are temporary (restart, network
  blip). If the ring changed every time a node blinked, data would move back and forth.
  Instead, the other replicas cover for it, and hinted handoff and repair catch it up when it
  returns. Removing a node for good is an explicit operator action (see Topology changes).

### Member states

| State | Meaning | Owns data now? | Gets writes? |
|---|---|---|---|
| `joining` | new node receiving its share of the data | no (not used for reads) | yes, as an extra copy |
| `up` | normal member | yes | yes |
| `down` | (local view) no recent heartbeat | yes | a hint is stored for it instead |
| `leaving` | handing its data to the nodes that take over | yes | yes |
| `left` | removed; remembered for 3 days so stale gossip cannot revive it | no | no |

The cluster status endpoint shows each member as seen by the node you ask:

```bash
curl -s http://127.0.0.1:7070/v1/cluster
```

Code: `crates/tidedb-node/src/membership.rs` (merge rules, liveness, rings) and `gossip.rs`
(join handshake, gossip rounds).

## Replication: keeping N copies

**The problem.** A machine can die at any moment, so every key is stored on N nodes (its
replica list from the ring, N = `--replication-factor`, default 3). The questions are how a
write reaches all of them, and what happens when some do not answer.

### Any node can coordinate

A client can send any request to any node. That node becomes the request's **coordinator**:

1. It works out the key's replica list from the ring.
2. It forwards the request to those replicas over the peer API, or handles it locally if it is
   one of them.

The client does not need to know where data lives. Any node, or any load balancer in front of
the nodes, works.

### Consistency levels: how many must answer

Each request names a **consistency level**: how many replicas must confirm before the
coordinator answers.

| Level | Replicas needed (N = 3) | Good for |
|---|---|---|
| `one` | 1 | lowest latency, highest availability, may read stale data |
| `quorum` (default) | 2 (a majority) | balanced: tolerates one node down, reads see the latest write |
| `all` | 3 | every copy confirmed; fails if any replica is down |
| `local_quorum` | a majority of the copies in the coordinator's region | several regions: never waits for another region |

A write is sent to **every** replica in parallel. The coordinator answers as soon as the
level is met, while the slower replicas still receive the write in the background. A read
asks every live replica, answers once enough have replied, and returns the version with the
highest timestamp.

**`local_quorum` across regions.** With copies in several regions, `quorum` is a majority of
all of them (4 of 6 with two regions of 3), so every request waits for a second region, tens of
milliseconds away. `local_quorum` counts only the copies in the coordinator's own region (2 of
its 3): a write is still sent to every copy everywhere, but the client gets its answer once
the local majority confirms, and a read asks only the local copies. Two `local_quorum`
requests coordinated in the same region overlap like `quorum` ones do (R + W > N inside the
region), so they read each other's writes; a reader in another region may see an older value
until the write arrives there, through the write itself, hints (if that region was unreachable)
or repair, which compares every copy of a range regardless of region. Losing a whole region
leaves `local_quorum` working in the others; `quorum` then works only if the remaining regions
hold a majority of the copies.

### Why `quorum` + `quorum` reads your writes (R + W > N)

With N = 3, a quorum write is confirmed by 2 replicas (W = 2) and a quorum read asks 2
replicas (R = 2). Since 2 + 2 > 3, any two replicas you read from share at least one replica
with any two that confirmed the write, so the read always meets the newest write.

**Worked example** (the test `quorum_read_after_quorum_write_sees_it_through_every_node`):

```
             replica A    replica B    replica C
write v1       v1           v1           v1        (at "all")
C is cut off   v1           v1           v1   ✂
write v2       v2 ✓         v2 ✓         v1        quorum met by A and B; C missed it
C is back      v2           v2           v1
read via C:    C asks everyone and uses the first 2 answers.
               Any 2 answers include A or B, so the newest version, v2, wins.
```

The test reads at `quorum` through every node, including the stale one, and always gets `v2`.

### Strict quorum: the trade-off

The original Dynamo paper used a **sloppy quorum**: if a replica was down, a write could be
stored on some other healthy node and still count towards W. That accepts more writes during
failures, but the R + W > N guarantee breaks, because the stand-in node is not one a later
read will ask. TideDB uses a **strict quorum**: only real replicas count. Writes for down
replicas are kept as hints (next section), but hints never count. In CAP terms, `quorum`
picks consistency over availability: with 2 of 3 replicas down, quorum requests fail with
`503 insufficient_replicas`, while `one` still works.

A failed write (`503`/`504`) may still have reached some replicas. Retrying is safe: the retry
gets a newer timestamp and wins.

### Read repair

When a read sees that some replicas answered with an older version, the coordinator sends
them the newest one in the background, after replying to the client. Data that is read often
heals itself. Data that is rarely read is covered by anti-entropy repair.

### Clock skew and causality

The clock-skew test runs node 0 with a clock **one minute ahead**:

1. A write through node 0 gets a timestamp one minute in the future.
2. Node 1, whose clock is correct, stores that write as a replica. Its hybrid logical clock
   jumps past that timestamp.
3. A later overwrite through node 1 is therefore newer, and wins.

With the clock step disabled, the same test fails: the overwrite gets an older timestamp and
loses.

Code: `crates/tidedb-node/src/coordinator.rs`.

## Hinted handoff

**The problem.** When a replica is down for a few minutes (a restart, a deploy, a network
blip), it misses writes. Something has to catch it up when it returns.

**The idea.** The coordinator keeps a note, a **hint**: "this write was meant for node C".
When C is back, the coordinator delivers its hints.

- A hint is stored when the coordinator already knows the replica is down, or when sending to
  it fails or times out.
- Hints live on disk in `hints/<target-node-id>.log`, using the same checksummed format as the
  write-ahead log. They survive a restart of the coordinator.
- Every `--hint-interval-ms` (10 s), a background loop delivers hints to every target that is
  up again, in batches. A hint file is deleted only after the target confirms. If delivery
  fails, it is retried next round.
- **Hints never count towards the consistency level.** A `quorum` write with one replica down
  is acknowledged by the two live replicas. The hint is extra (see *strict quorum* above).

**Limits.** Hints are a fast path, not the guarantee:

- Hints older than `--max-hint-window-secs` (3 hours) are dropped. After a long outage it is
  cheaper to compare data than to replay hours of writes.
- Each target's hint file is capped at `--max-hint-bytes` (64 MiB), so a long outage cannot
  fill the coordinator's disk.
- Hints are not fsynced. Losing some in a power cut is acceptable.

Whatever hints miss, anti-entropy repair (next section) fixes. Cassandra makes the same split:
`max_hint_window` plus repair.

**Deletes travel as hints too.** A delete is a tombstone write, so a replica that was down
during a delete gets the tombstone when it returns. It does not hand the old value back. The
test `delete_while_a_replica_is_down_stays_deleted` checks this.

Code: `crates/tidedb-node/src/hints.rs` and the delivery loop in `coordinator.rs`.

## Anti-entropy repair

**The problem.** Hints and read repair fix most gaps, but not all: a hint can expire or be
dropped, a coordinator's disk can die, and keys that nobody reads never get read-repaired.
Something must regularly check that replicas really hold the same data. The name means
"working against disorder".

**The naive way** is for replica A to send all its keys to replica B for comparison. That
moves the whole dataset every time, even when everything already matches.

**Fingerprints and Merkle trees.** TideDB compares compact fingerprints instead:

1. Each side splits the range into **1,024 buckets** by token. For each bucket it computes a
   fingerprint: the XOR of a hash of every record in it (key + timestamp + tombstone flag).
   XOR does not care about order, so one sequential scan of the range is enough. Ranges are
   cheap to scan because SSTables are sorted by token.
2. A **Merkle tree** is built over the 1,024 fingerprints. Pairs of hashes are hashed
   together, level by level, until one **root hash** is left.
3. A sends its root to B. **Equal roots mean the replicas match**, and the exchange ends: 8
   bytes sent.
4. Otherwise B sends back its 1,024 bucket fingerprints (8 KiB). A finds the buckets that
   differ and fetches only the records in those buckets.
5. For every key in those buckets, each side keeps the version with the higher timestamp.
   A pulls what it lacks and pushes what B lacks. A never pushes a key that B does not
   replicate. Otherwise a node that just handed over a range, and cleaned it up, would get
   the range back. A test caught exactly this.

Measured by `one_differing_key_is_repaired_with_a_tiny_transfer`: two replicas with 10,000
keys, each with one key newer than the other. Repair compared 142 ranges, found 140 in sync,
and moved **2 records**: exactly the two that differed.

**When repair runs:**

| Trigger | What is repaired |
|---|---|
| Every `--repair-interval-secs` (10 min; `0` disables) | ranges where this node is the **primary**, against the other replicas, so each range is repaired once per cycle, not N times |
| `POST /v1/admin/repair` (or `tidedb cluster repair`) | every range this node replicates; returns ranges compared, in sync, records moved, errors |
| Membership change | ranges this node just **gained**, pulled at once from the other replicas |

Repair handles one range at a time with a short pause between ranges (`--repair-pause-ms`), so
it does not starve client traffic.

**Tombstones and the grace period.** Repair copies tombstones like any other record, so a
replica that missed a delete gets it on the next repair. This is why tombstones are kept for
the grace period (`--gc-grace-secs`, 10 days): every replica must be repaired at least once
in that window. A node that was down for longer may still hold values whose tombstones have
already been purged elsewhere. If it rejoined as is, repair would copy those deleted values
back to the other replicas. The node logs a warning at startup in that case. The fix is in
the runbook: wipe the node and rejoin it.

**Cleanup.** After a node joins, the existing nodes still hold copies of the ranges they
handed over. `POST /v1/admin/cleanup` runs a full compaction that drops every record whose key
this node no longer replicates. Cassandra has the same `nodetool cleanup`.

Code: `crates/tidedb-node/src/repair.rs`.

## Topology changes

Adding and removing nodes is where distributed databases most often lose data. TideDB
handles three cases.

**Joining (scaling out).** A new node must not answer reads before it has data. Otherwise a
quorum read could combine the empty new node with one replica that missed a write, and return
nothing for a key that exists.

1. The new node enters as `joining` and announces this to every node directly.
2. From then on, coordinators send it a copy of every write for its future ranges. It is a
   **pending owner**: the copy does not count towards the consistency level, and reads do not
   use the node yet.
3. It **streams** its future ranges from every current replica of them, using the repair
   exchange, so the newest version of every key wins.
4. It becomes `up`, and only then reports ready. A final repair pass catches any write that
   was in flight during the switch.

The join test checks every step:

- One replica misses 1,000 writes.
- A fourth node joins while a reader keeps doing quorum reads and a writer keeps writing.
- The new node holds all of its keys the moment it reports ready.
- Every quorum read during the join is correct.

With streaming disabled, the test fails: 788 keys are missing.

**Decommissioning (scaling in).** `POST /v1/admin/decommission` on the node that should
leave:

1. The node becomes `leaving` and announces it. Writes now also go to the nodes that will take
   over its ranges.
2. It pushes each of its ranges to the node that takes it over.
3. It becomes `left`, announces it, and exits.

If any range cannot be handed over, the node returns to `up` and reports the error. It never
leaves data behind.

The hand-over can take minutes, and the client that asked may go away meanwhile (a timeout, a
dropped `kubectl exec`, an operator that restarts). An HTTP server drops a request's handler
when its client disconnects, so if the handler did the work, the decommission would stop
halfway and leave the node `leaving` for good. The node therefore runs the decommission as one
of its own background tasks and the request only waits for the result; a second request while
it runs waits for the same result. A test cuts the client off halfway: with the work done in
the handler, the node never becomes `left`.

**Scaling in on Kubernetes: the operator.** Kubernetes removes the highest pods of a StatefulSet
when its replica count goes down, without asking the database. The TideDB operator
(`crates/tidedb-operator`) closes that gap. An *operator* is a program that runs in the cluster,
watches a resource describing what the user wants (here a `TideDBCluster` with the number of
nodes) and changes the cluster one step at a time until it matches. Each pass reads the current
state again: the resource, the StatefulSet, its volume claims and the member list from
`GET /v1/cluster`. Then a pure decision function picks one step: raise the replica count;
choose the highest pod and record it with its node ID in the resource's status; send it the
decommission request; once the node is `left`, lower the replica count by one; delete the
pod's volume claims; or wait and say why. Because every pass starts from what it reads, and the
one choice it cannot read back (which node it picked) is stored in the status first, the
operator can be restarted at any point.

Reading first and writing afterwards leaves a gap: someone may change the resource or the
StatefulSet in between. Kubernetes closes it with *optimistic concurrency*. Every object has a
`resourceVersion` that changes with every change; a write can say which version it was based
on, and the API server refuses it if the object has moved on. Nothing is locked: a writer that
lost the race finds out and tries again with fresh data. The operator's status writes and
replica-count changes all carry the version it read, so it never records a decommission for a
`spec.replicas` that was just raised, and never lowers a replica count that someone else just
changed; it simply starts a new pass.

Matching pods to nodes uses the advertised address (`tidedb-3.tidedb-peer...` belongs to pod
`tidedb-3`). After a scale-in and a new scale-out the member list can hold the old `left` node
and the new one under the same address, so the operator follows the recorded node ID and counts
only members that have not left: a fresh pod that has not joined yet never looks like the old
node that left. It starts a decommission only while every pod is ready and every other node is
`up` with exactly one node per pod, so a member list from a node that has just restarted and
does not know everyone yet cannot mislead it. See
[deployment.md](deployment.md#scaling) for how to use it.

**Removing a dead node.** If a machine is gone for good,
`POST /v1/admin/remove/<node-id>` on any live node marks it `left` on its behalf. The nodes
that take over its ranges pull them from the remaining replicas, which restores the
replication factor. Removing a node that is still up is refused: decommission it instead, so
its data is handed over properly.

Code: `crates/tidedb-node/src/topology.rs`; the operator in `crates/tidedb-operator`
(`plan.rs` holds the decision rules).

## Backups and restore

A cluster backup is every node's snapshot, copied off the nodes (`tidedb cluster snapshot`).
The nodes' snapshots are taken a few milliseconds apart, so the backup is not one instant, but
it holds **every write acknowledged before the backup started**: an acknowledged write is on at
least one replica, every member is snapshotted (the command refuses to run with a member down),
and each snapshot holds everything its node acknowledged before. Different replicas may hold
different versions of a key; that is fine, because the restore resolves them the way reads do.

**Restore loads instead of copying files.** Copying each node's snapshot into a new node with the
same node ID would only work for a cluster of the same size. Instead `tidedb restore` merges the
snapshots of all nodes into one record per key (the highest timestamp wins, deletes included)
and loads those records into the new cluster through any node, which sends each record to its
replicas under the new cluster's ring. Two details matter:

- **Timestamps are kept.** A restored value keeps the timestamp it had, so last-write-wins still
  orders it correctly against other copies. The coordinator moves its hybrid logical clock past
  the newest loaded timestamp (replicas already do this for every write they receive);
  otherwise a node whose wall clock is behind the old cluster's would give new writes lower
  timestamps than the restored data, and those new writes would lose.
- **Verification reads every key back** through the normal client API at `quorum`, comparing
  value and timestamp, so a restore that finishes has proved that every key came back.

**Object storage.** The CLI talks to S3-compatible storage itself: `PUT` and `GET` of objects
over HTTP, each signed with AWS Signature Version 4 (an HMAC-SHA256 over a canonical form of
the request, keyed with a key derived from the secret, the date and the region). That is about a
hundred lines on top of the HTTP and cryptography libraries TideDB already uses, instead of an
SDK.

## Paged scans: listing every key

A read needs the key. To list the keys of a cluster, export its data or visit every key in a
batch job, `GET /v1/scan` returns the keys one page at a time (`tidedb scan` follows the pages
to the end).

**Token order, not key order.** Every node stores its records sorted by token (the key's hash),
then key: that is how the memtable and the SSTables are sorted, and how the ring divides the
data. A scan therefore returns keys in `(token, key)` order. It looks random to a person, but no
node has to sort anything, and the position reached so far is just a token and a key. A scan in
key order would have to ask every node for its smallest keys and merge them, for every page.
Ordered range queries ("`user:100` to `user:200`") would need data partitioned by key range, a
different design.

**The cursor is a position, not a node.** A page ends with `next`, a cursor such as
`00a3f2c4e5b6d7e8.757365723a3432`: 16 hex digits of token, then the last key returned (in hex).
It names no node and no range, so it stays valid when nodes join, leave or are removed between
pages: the next page looks at the ring as it is then and continues at the same position. Pages
only move forward, so a key is returned at most once. `next` is `null` only at the end of the
ring.

**One page on one node.** `Engine::scan_page(lo, hi, after, limit, max_bytes)` returns the
newest version of each key in the token interval `[lo, hi]` that comes after the position, up to
a record count and a byte count, and whether more records follow. It is the k-way merge
compaction uses, over the memtables (copying at most one page from each) and every SSTable, read
block by block from the block that holds the start position (found in the block index). Memory
is one block per SSTable plus the page, however large the interval. Deletes (tombstones) are
included, because the coordinator needs them.

**One page across replicas.** The coordinator splits the ring into intervals that do not wrap,
each with its replicas, and walks them in token order from the cursor. For each interval it asks
the replicas the way a read does (every live replica, waiting for as many answers as the
consistency level needs) and keeps, for each key, the version with the highest timestamp. A
newer delete on one replica therefore hides an older value on another, and deleted keys are left
out of the answer. Two rules keep the merge correct:

- **A short answer only counts up to its last record.** Each replica stops at the page's record
  or byte limit. If one replica stopped early (say, its values are large), it has said nothing
  about the keys after its last record, and another replica's answer cannot speak for them: a
  key only it holds would be skipped for good. So the merged answer stops at the smallest last
  record of any replica that said "more follows", and the page ends there.
- **Bounded work per page.** A page ends after `limit` records (deletes count too, so a range
  full of deletes cannot make one page read without end), at about 4 MiB, after 64 intervals,
  or at the end of the ring. A page can thus hold fewer keys than asked for, or none, while
  `next` is not `null`; clients simply follow `next`.

**What a scan guarantees.** For each key, the page that covers it behaves like a read at the same
consistency level: at `quorum`, a value written at `quorum` before that page was requested is
returned (or a newer one), and a key deleted that way is not. Pages run at different times, so a
scan is not a snapshot of one instant: keys written or deleted during a scan may or may not
appear. Scans do not repair replicas (anti-entropy repair does that), and a scan at `one` can
miss what only other replicas hold, exactly as a read at `one` can. A full scan reads every key
from the replicas the level needs, about as costly as reading every key once, so exports should
run at `one` or `quorum`, not `all`.

Code: `Engine::scan_page` in `crates/tidedb-storage/src/engine.rs`; the cursor, the merge and
the page walk in `crates/tidedb-node/src/scan.rs`.

## TLS: encryption and who may join

Without TLS, everything TideDB sends crosses the network as plain text: client reads and
writes, and between nodes the gossip, replicated writes, hints and repair data. Anyone on the
path can read it, and anything that can reach a peer port can pretend to be a node.

**TLS** (Transport Layer Security) fixes both. It wraps a TCP connection so that what passes
through is encrypted, and the server proves who it is with a **certificate**: its public key
plus the names it is valid for, signed by a **certificate authority** (CA) the client trusts.
Proving means the server signs part of the handshake with the private key that matches the
certificate, which only the real server has. In **mutual TLS** the client does the same, so
both ends know who is on the other side.

A TideDB cluster has its own CA. With `--tls peer` (or `all`), the peer API uses mutual TLS:

- The listening node accepts a connection only if the caller presents a certificate signed by
  the cluster's CA. Anything else is refused during the handshake, before a single request is
  read: a node from another cluster's CA cannot join, receive replicas or stream data away.
- The calling node trusts only the cluster's CA (never the system's list of public CAs) and
  checks that the peer's certificate names the address it dialled, the advertised address it
  learned from the seed list or gossip. Another holder of a cluster certificate cannot answer
  in a node's place at that node's address.

With `--tls client` (or `all`), the client API is HTTPS. Clients trust the cluster's CA
(`--ca-cert` in the CLI), or a public CA if the node has a certificate from one.

Some details and their trade-offs:

- **One certificate per node, used both ways.** The node presents the same certificate as a
  server (to clients and calling peers) and as a client (when it calls peers). It therefore
  needs both uses ("server authentication" and "client authentication") and must name every
  address the node is reached by. One file is simpler to manage than two; the cost is that the
  client and peer APIs cannot have different certificates.
- **The handshake happens in the connection's own task**, with a 10-second limit, so a client
  that connects and then stays silent cannot hold up the loop that accepts new connections.
  Failed handshakes are counted (`tidedb_tls_handshake_failures_total`) and logged at debug
  level, because on an exposed port they are mostly scanners and plain-HTTP requests.
- **Connections are reused.** A handshake costs a few round trips and some public-key
  arithmetic, but nodes keep their connections to each other open (pooled), so handshakes are
  rare and steady-state cost is the symmetric encryption of each message.
- **Files are read once, at startup.** Rotating a certificate means restarting the node; with
  the same CA, the other nodes accept the new certificate at once (see the rotation runbook in
  [operations.md](operations.md#runbook-rotate-certificates)).
- **No mixed mode.** A node with TLS cannot gossip with a node without it, so all nodes of a
  cluster must change mode together.

TideDB uses the rustls library (TLS written in Rust) with the ring cryptography library.
rustls flags ring as lacking a *post-quantum* key exchange, one that a future quantum computer
could not break; TideDB accepts that for now, because the classic key exchange it uses
(X25519 or P-256) is secure against today's attackers.

TLS answers "who is this machine?", not "who is this user?": until authentication exists, any
client that can reach the client port and trusts the CA can read and write.

Code: `crates/tidedb-node/src/tls.rs` (certificates and configurations),
`crates/tidedb-node/src/http.rs` (handshakes in the serve loop),
`crates/tidedb-node/src/transport.rs` (calls to peers), `crates/tidedb-cli/src/certs.rs`
(`tidedb certs`).

## Authentication: who may do what

TLS proves to a client that it talks to a real node, and lets only cluster members use the peer
API. It does not say which *clients* may use the client API. **Authentication** answers "who is
calling?" and **authorization** answers "may they do this?". TideDB answers both with bearer
tokens: a client sends a long random secret in the header `Authorization: Bearer <token>`, and
the node looks it up in its token file (`--auth-tokens`), which gives the token a name and a
role (`monitor`, `read`, `write` or `admin`, each allowing what the one before allows).

How a request is checked: an axum middleware layer wraps every route of the client API and runs
before the handler. It takes the route the request matched (for example `/v1/kv/{key}`, not the
raw path, so odd spellings of a path cannot slip past) and the method, and looks up the role
needed: none for the health probes, `monitor` for metrics and cluster status, `read` for `GET`
of a key and for scans, `write` for `PUT` and `DELETE`, `admin` for anything else, including any endpoint
added later and not yet listed (a new endpoint is never open by mistake). Requests that match no
route need a token of any role. A refused request gets `401` or `403` and never reaches the data.

Some decisions and their trade-offs:

- **The node stores hashes, not tokens.** The token file holds the SHA-256 of each token, so a
  leaked copy of the file lets nobody in. Passwords need deliberately slow hashes because
  people pick guessable ones; tokens are 256 random bits, which nobody can find from their hash,
  so a fast hash is enough and checking a request costs about a microsecond.
- **Lookup instead of comparison.** The node hashes the token it received and looks the hash up
  in a map. Comparing secrets byte by byte can leak, through response times, how many leading
  bytes of a guess were right; with a hash lookup an attacker cannot steer a guess's hash toward
  a stored one, so timing reveals nothing useful.
- **Ordered roles.** Four roles in a line cover the real users (monitoring, readers,
  applications, operators) and make a check one comparison. Per-key permissions are not
  supported.
- **Reload without a restart.** The node re-reads the token file every 2 seconds when it
  changes, so a leaked token is revoked in seconds. A broken file is ignored rather than
  applied: failing open would let everyone in, and failing closed would stop the cluster for a
  typo. `tidedb_auth_token_file_valid` shows when that happens.
- **Tokens instead of client certificates or signed tokens.** Client certificates would need
  revocation lists to withdraw one, and signed tokens (JWT) need key management, expiry and a
  login service. A file of hashed tokens is simple to inspect, change and revoke.

Code: `crates/tidedb-node/src/auth.rs` (token file, roles, middleware, reload),
`crates/tidedb-cli/src/token.rs` (`tidedb token create`).
