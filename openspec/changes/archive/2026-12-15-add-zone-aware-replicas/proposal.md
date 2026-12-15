# Proposal: zone-aware replicas

## Why

A key's N copies go to the first N distinct nodes clockwise on the ring. Nothing stops two or
all three of them from sitting in the same rack or cloud availability zone. When that zone
fails (a power or network outage, a cloud zone incident), every key with two of its three
copies there can no longer be read or written at `quorum`, even though the cluster as a whole
still has most of its nodes.

Placing the copies of each key in different zones turns "lose a zone, lose some keys" into
"lose a zone, keep every key readable and writable at `quorum`", which is the main reason to run
a cluster across zones at all.

## What changes

- **Zone of a node.** `--zone` (`TIDEDB_ZONE`) names the failure domain a node runs in: a rack,
  a cloud availability zone or a room. Empty (the default) means no zone. The zone is recorded
  in the node's identity on first start; a restart with another zone is refused, because moving
  a node's data between zones is a decommission and a new join.
- **Placement.** A key's replicas are found by walking clockwise from its position, first taking
  only nodes from zones that hold no copy yet; once every zone holds a copy, the walk takes the
  next nodes not chosen yet. With N = 3 and three zones every key has one copy per zone; with
  two zones, two copies in one and one in the other. Nodes without a zone count as one zone, so
  a cluster without zones places every key exactly as before.
- **Gossip.** Each member's zone travels with its state. It is added at the end of the
  gossip and join messages, where nodes of version 0.2 stop reading, so a rolling upgrade from
  0.2 keeps working.
- **Status.** `GET /v1/cluster` gives each member's `zone`, and `tidedb cluster status` shows a
  `ZONE` column.
- **Scan pages (review follow-up).** `Engine::scan_page` treats a byte limit of 0 as 1, so a
  page always holds at least one record when the interval has one; the docs say that a single
  record larger than the 4 MiB page budget is returned alone in its page.
- Docs: zones in docs/architecture.md (partitioning), docs/operations.md (setting zones,
  adding zones to a running cluster, upgrade order), docs/testing.md, README, CHANGELOG.

## Who benefits

Operators who run TideDB across racks or availability zones: losing a whole zone keeps every
key readable and writable at `quorum` when the cluster has at least N zones.

## Out of scope

- Several regions (a replication factor per region, a consistency level that waits only for the
  coordinator's region): the next roadmap step, which builds on zones.
- Setting the zone from the Kubernetes node label in the Helm chart. The chart runs one
  StatefulSet whose pods do not know their node's zone; the server and the docs support it
  through `TIDEDB_ZONE`, and the chart can follow.
- Changing the zone of an existing node in place, or giving zones to the nodes of a running
  cluster in place: both would move many replica lists at once. The supported path is to add
  nodes with zones and decommission the old ones, one at a time.
- Balancing load across zones of different sizes. With N = 3 and zones of 1, 1 and 2 nodes, the
  single nodes hold every key; the docs recommend the same number of nodes in each zone.
