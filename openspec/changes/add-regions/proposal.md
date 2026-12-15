# Proposal: several regions

## Why

Zones protect a cluster against losing a rack or an availability zone, but every node still
sits in one place. A cluster that spans regions (data centres far apart, tens of milliseconds
from each other) has two needs zones do not meet:

- **Copies in every region.** If a region is lost, the other regions must still hold every key,
  and the operator wants to say how many copies each region keeps (three in the main region,
  two in a smaller standby region).
- **Local latency.** A `quorum` request over all copies of a key waits for a remote region on
  every request. Applications that read and write close to their users want to wait only for
  the copies in the coordinator's own region, and let the remote copies catch up.

## What changes

- **Region of a node.** `--region` (`TIDEDB_REGION`) names the region a node runs in. Empty
  (the default) means no region. Zones are places inside a region. Like the zone, the region
  is stored in the node's identity on first start, and a restart with another region is refused.
- **Replication factor per region.** `--replication-factor` takes either a number, which is the
  number of copies in each region (a cluster without regions is one region, so this keeps its
  meaning), or a list `REGION=N,...` such as `eu-west=3,us-east=2`. With a list, regions not
  listed hold no copies, and a node in such a region (or without a region) is refused at start.
  The setting is part of the cluster settings: a joining node with another setting is refused.
- **Placement.** Each region's copies are chosen by the zone-aware walk among that region's
  nodes only, so every region holds its count of copies, spread over its zones. A cluster
  without regions places every key exactly as before.
- **`local_quorum`.** A new consistency level for reads, writes, deletes, scans and loads:
  the coordinator waits for a majority of the key's replicas in its own region. Writes are
  still sent to every replica; remote ones that miss a write get it from hints, read repair or
  anti-entropy repair, which already work across regions. `quorum` and `all` keep counting
  every replica in every region.
- **Status.** `GET /v1/cluster` gives each member's `region` and the cluster's `replication`
  setting, and `tidedb cluster status` shows a `REGION` column.
- **Older nodes.** Regions travel with zones at the end of the gossip and join messages. A node
  now notices when a message comes from a 0.2 node (the message ends before the zones) and logs
  a warning, at most once a minute, when this node or a known member has a zone or a region:
  0.2 nodes ignore both and place keys differently (review follow-up from zone-aware replicas).
  A field at the end of a message that fails to decode for another reason than the end of the
  input is logged at debug level (review follow-up).
- **Helm chart.** `topology.fromNodeLabels` sets each pod's zone and region from its node's
  `topology.kubernetes.io/zone` and `topology.kubernetes.io/region` labels, which Kubernetes
  1.35 and later copies onto pods; read through the downward API, no extra permissions.
- Docs: regions in docs/architecture.md, docs/operations.md (setting regions, choosing
  consistency levels across regions, adding a region), docs/deployment.md (zones in the
  chart), docs/testing.md, README, CHANGELOG.

## Who benefits

Operators who run one cluster across regions: losing a region keeps every key in the others,
and applications get answers at the speed of their own region with `local_quorum`. Kubernetes
users get zone-aware replicas from the chart without setting zones by hand.

## Out of scope

- Changing the per-region list of a running cluster (adding a region to the list, or changing a
  count): it would move many replica lists at once. With a single number, adding a region is an
  ordinary join of its nodes, one at a time; the docs describe it.
- A `local_one` level or a read that falls back to another region; per-request choice of a
  region other than the coordinator's.
- Preferring sources in the local region when a joining node streams data, and limiting
  bandwidth between regions.
- One StatefulSet per zone or per region in the chart, and running one Helm release across
  several Kubernetes clusters.
