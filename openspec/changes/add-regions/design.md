# Design: several regions

## Context

Zone-aware replicas made `Ring::replicas(token)` walk the ring twice: first one node per zone,
then the next nodes not taken, until N. Everything that needs a replica list (placement for
reads and writes, hints, repair's ranges, streaming, scans, loads) goes through it. The
coordinator counts answers with `Consistency::required(replicas.len())`. Zones travel at the end
of the gossip and join messages in a `Trailing` field that 0.2 nodes do not read; that layout is
not released yet, so it can still change.

## Decisions

### Regions are an outer level of the zone walk

```text
replicas(token):
    for each region R with copies(R) > 0:
        want = min(copies(R), members of R)
        zone walk (both passes) over the members of R only, until want
    order the regions by the walk step of their first copy; concatenate
```

Each region's list depends only on that region's members, their zones and positions, so adding
or removing a node in one region changes no other region's list; inside the region the zone
walk's movement property holds (at most one member replaced). The first node clockwise is
always taken by its region (if that region holds copies), so it stays the primary. With one
region (no regions at all, or every node in the same one) the result is the zone-aware list in
the same order: clusters without regions keep their placement and move no data on upgrade. The
property test of zones is extended to regions, and a reference test compares single-region
rings with the zone-aware walk.

Cost: a region's walk skips other regions' positions, so in a region with few nodes it walks
further. Ranges are computed once per ring change; with 14 nodes of 128 positions the walk is
still a few thousand steps per arc.

### The replication setting

`--replication-factor` keeps its flag and variable and accepts:

| Value | Meaning |
| --- | --- |
| `3` | 3 copies in every region; without regions, 3 copies (as before) |
| `eu-west=3,us-east=2` | 3 in `eu-west`, 2 in `us-east`, none elsewhere |

A single number grows with the cluster: the first node of a new region joins as any node does
and receives a copy of every key (its region now holds copies), streaming them before it is
`up`. A list is fixed at cluster creation; changing it is out of scope, because it would change
many lists without streaming. Counts are 1 to 64, names follow the zone rules. With a list, a
node without a region or in a region the list does not name is refused at start: it could
never hold data, and `local_quorum` through it could never succeed.

The setting is canonical (`Replication` with `Display`, list sorted by name), so the join check
compares strings. The join request keeps its 0.2 `replication_factor: usize` field: the number
for a single number, 0 for a list, so a 0.2 seed refuses a node with a list (it compares 0 with
its own number). The canonical setting travels at the end of the join request. A seed compares
it when present; for a 0.2 joiner (none present) it compares the number and refuses when the
cluster uses a list.

`GET /v1/cluster` keeps `replication_factor` (the largest count of any region, which is what the
operator compares the replica count with) and adds `replication`, the setting as text.

### `local_quorum`

`Consistency::LocalQuorum` (`local_quorum` in the API and CLI). One helper decides which replicas
count and how many must answer:

```text
voters(cl, replicas, ring, my_region):
    local_quorum: local = replicas whose region is my_region
                  none -> 503 unavailable "region X holds no replica of this key"
                  (local, len(local)/2 + 1)
    otherwise:    (replicas, cl.required(len(replicas)))
```

Writes, deletes and loads send to every replica and pending owner as before and count only
acknowledgements from voters. Reads and scans ask only the voters, so a `local_quorum` read
never waits for, or sends traffic to, another region; read repair fixes only those replicas.
Remote replicas get missed writes from hints (stored when the send fails or times out, in the
background after the client has its answer) and from anti-entropy repair, which compares every
replica of a range regardless of region. Nothing about hints or repair changes.

Guarantees: `local_quorum` reads see `local_quorum` writes coordinated in the same region
(majorities of the same local replicas overlap). Across regions there is no such promise until
the write has reached the other region; `quorum` (a majority of all copies) and `all` keep
their guarantees across regions. The docs say this in plain words, with a table of which levels
survive the loss of a region.

### Location on the wire

`MemberState` gains `region` next to `zone` (both `#[serde(skip)]`). The trailing field of the
gossip messages becomes a list of `Location { zone, region }`; the join request's becomes
`JoinExtra { zone, region, replication }`. Merging treats the location as one value: a newer
state without a zone and without a region keeps the known location, a state with one fills in
a missing location. The ring signature includes the region.

### Knowing when a peer is 0.2

`Trailing<T>` becomes `Trailing<T>(Option<T>)`: `None` when the input ended before the field (a
0.2 sender) or the field could not be decoded. The second case is told apart from the first by
comparing the error with postcard's end-of-input error, and logged at debug level. Messages
expose `from_0_2()`. On gossip, gossip replies and join messages from a 0.2 node, the node logs
a warning at most once a minute if its own location or any known member's is non-empty: 0.2
nodes place keys without zones and regions, so their lists differ. A cluster without zones or
regions, the normal state during an upgrade from 0.2, stays quiet.

### The chart

`topology.fromNodeLabels` (default false) adds `TIDEDB_ZONE` and `TIDEDB_REGION` with
`valueFrom.fieldRef` on `metadata.labels['topology.kubernetes.io/zone']` and `.../region`, and a
`topologySpreadConstraints` entry on the zone label (`ScheduleAnyway`). Kubernetes 1.35 and
later copies the node's labels onto the pod at scheduling (the PodTopologyLabels admission
plugin, on by default). A missing label gives an empty value, which means no zone. No
ClusterRole, no init container. Turning it on for an existing release is refused by every node
whose data directory pinned an empty zone, so the docs say it is for new releases (or new pods
added one at a time, with old ones decommissioned). The end-to-end test labels the kind node
and installs with it on.

## Risks

- **Too few nodes in a region** for its copies: every node of the region holds every key. Same
  as zones; the status shows regions.
- **`local_quorum` hides lag**: an application reading in another region may see older data.
  Documented, with `quorum` as the cross-region choice.
- **A list that leaves a region out** makes nodes there refuse to start, rather than silently
  holding no data.
- **0.2 nodes in a cluster with regions** would place keys differently; the warning makes it
  visible and the docs keep the upgrade order (upgrade every node first).
