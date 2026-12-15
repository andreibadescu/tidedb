# Design: zone-aware replicas

## Context

`Ring::replicas(token)` walks the sorted ring positions clockwise from the token and takes the
first N distinct nodes. Everything that needs a replica list (the coordinator's placement for
reads and writes, hints, repair's ranges, streaming on join and leave, scans) calls it or
`Ring::ranges()`, which labels each arc between two positions with `replicas()` of its end.
Membership rebuilds the ring when the set of data-owning members or their status changes.

Member state travels in postcard messages (`GossipMsg`, `GossipReply`, `JoinRequest`,
`JoinReply`). Postcard is not self-describing: a field added to `MemberState` would shift every
following byte, and a 0.2 node could no longer read a message from a newer node. The message
layout has not changed since 0.1.0.

## Decisions

### The placement walk

```text
replicas(token):
    walk clockwise from token; take a node if its zone holds no copy yet
        stop at N nodes, or when every zone of the ring holds a copy
    if fewer than N: walk again from token; take nodes not taken yet until N
```

The first node clockwise is always taken, so the primary and the primary shares do not change.
When every node is in the same zone (or none has a zone), the first pass takes only the first
node and the second pass takes the next distinct nodes: exactly the old list, in the old order.
So clusters without zones keep their placement and need no data movement on upgrade.

The list depends only on the ring positions and the zones, so every node that knows the same
members and zones computes the same lists. Each arc between two positions still has one list,
so `ranges()`, repair, streaming and scans work unchanged.

**Movement.** Adding a node changes a key's list only if the walk now takes the new node, and
then at most one other member drops out (none while the cluster has fewer than N nodes; in the first pass the new node takes the place of the
member it now comes before in its zone, or of the last first-pass member when its zone is new;
in the second pass, of the last member). Removing a node is the reverse. So a join or leave
still leaves at most one replica of any key without its data until streaming finishes, the
property that keeps `quorum` reads correct during topology changes. A property test checks this
on random clusters with zones.

**Unequal zones.** Copies follow zones, not node counts: with N = 3 and zones of 1, 1 and 2
nodes, the single nodes hold every key and the other two half each. The docs recommend the same
number of nodes in each zone; the primary share in `tidedb cluster status` stays as it is.

### Zone names and the identity

`--zone` is at most 64 characters of ASCII letters, digits, `-`, `_` and `.` (cloud zone names
such as `eu-west-1a` fit). It is stored in `node.json` on first start (`zone`, with an empty
default, so 0.2 identities read as "no zone" and 0.2 binaries ignore the field). A start with a
different zone fails with both names: changing a node's zone would change many lists at once,
with no streaming for an `up` node, so the supported path is decommission and a new join.

### Zones on the wire

`MemberState` keeps its postcard layout; its `zone` is `#[serde(skip)]` and travels in a field
added at the end of each message:

```text
GossipMsg   { cluster, members, zones }      zones[i] is members[i]'s zone
GossipReply { members, zones }
JoinRequest { cluster, replication_factor, vnodes, member, zone }
JoinReply   Accepted { members, zones } | Refused { reason }
```

A 0.2 node decodes the message up to `members` (or `member`) and ignores the rest: postcard's
`from_bytes` does not require the input to end there. A newer node reading a 0.2 message finds
no more bytes; the added field's type (`Trailing<T>`) turns "the input ended" into the default
(no zones). A `zones` list whose length differs from `members` is ignored as a whole. Only the
last field of a message may be a `Trailing`, so a decoding error there cannot hide a later
field. A unit test keeps copies of the 0.2 message types and decodes in both directions.

**Merging.** A member's zone never changes (the identity pins it), so membership keeps the first
non-empty zone it learns for a member: a newer state without a zone (relayed by a 0.2 node)
keeps the known zone, and an equal or older state with a zone fills in a missing one. The ring
rebuild signature includes zones, so learning a zone rebuilds the ring.

**Mixed versions.** A 0.2 node does not know zones and places keys as before. That is right
while no node has a zone, which is the case during an upgrade from 0.2. The docs say to give
nodes zones only after every node runs this version. A cluster where every node is this version
spreads zones transitively: whoever holds a member's state also holds its zone, because every
message that carries the state carries the zone.

### Adding zones to a running cluster

Nodes of an existing cluster have no zone and the identity pins that. Adding a node with a zone
is an ordinary join: with N = 3 and one zone of three nodes, the new node in zone `b` becomes a
replica of every key and streams all of them before it is `up`. Old nodes are then replaced one
by one (a new node with a zone joins, an old one is decommissioned). Each step is one join or
one leave, with the streaming and the one-replica-at-a-time property above. A cluster test adds
a node in a new zone to three nodes without zones and checks it holds every key.

### The scan byte limit

`Engine::scan_page(.., max_bytes = 0)` copied no record from the memtables, so no memtable
boundary was recorded and the page came back empty with `more = true`. Callers always pass a
positive budget, but the engine now treats 0 as 1, like `limit`: a page always holds at least
one record when the interval has one after the start. A record larger than the budget is still
returned alone, so a page can exceed 4 MiB by at most one record; the scans spec says so.

## Risks

- **A node learns a member before its zone** would compute other lists than its peers. In a
  cluster of this version that cannot happen (zones travel with states); with 0.2 nodes present
  it can, which is why zones wait until the upgrade is complete. The docs give the order.
- **Unequal zones** overload the nodes of small zones. Documented; the status shows each
  member's zone so it is visible.
- **Fewer zones than N** puts two copies in one zone: losing that zone loses `quorum` for those
  keys. The docs say to run at least N zones for the zone-loss guarantee.
