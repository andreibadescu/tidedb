# Proposal: remember the cluster's members across restarts

## Why

The kind end-to-end test failed on `main` after the zone-aware replicas change: three writes
acknowledged at `quorum` during a rolling restart were not found afterwards. The pod logs show
why, and the cause is older than zones:

1. Pod 0 is the cluster's only seed. When it restarts, it has no other seed to ask, so it starts
   with the only member it knows: itself ("continuing with the members known so far").
2. It is ready at once and coordinates requests with a ring of one node, where every key's one
   replica is pod 0. A `quorum` write through it is acknowledged by pod 0 alone.
3. About four seconds later the other nodes gossip to it and its ring has three nodes again. A
   `quorum` read through another node can ask the two replicas that never got the write.

So for a few seconds after the seed restarts, `quorum` writes are not on a majority of their
real replicas, which breaks "a `quorum` read sees the latest `quorum` write". Earlier CI runs
passed only because the writer happened to stop before pod 0 took writes.

## What changes

- A node keeps the members it knows (their IDs, addresses, generation, version, status, ring
  positions and zones) in `<data-dir>/members.json`, written whenever that list changes.
- On start, before joining, a node reads the file and adds those members to its view. A seed
  that restarts with no other seed to ask then starts with the ring it had, so the replicas it
  writes to are the real ones, and its gossip reaches the other members at once instead of
  waiting for them to find it. Members it loads count as alive until the usual failure timeout
  passes without a heartbeat, like members learned from gossip.
- Newer information from gossip replaces what was loaded, as it replaces any older state. A
  missing or unreadable file is logged and ignored (the node starts as before).
- Docs: the data directory listing in docs/operations.md, membership in docs/architecture.md,
  docs/testing.md and the CHANGELOG.

## Who benefits

Everyone who restarts a seed node: rolling restarts on Kubernetes (pod 0 is the seed), or any
cluster with a single seed address. `quorum` stays correct through the restart.

## Out of scope

- Listing several seeds in the Helm chart: with the members remembered it is not needed, and
  choosing which seed may start a new cluster needs its own design.
- Waiting for an answer from a remembered member before becoming ready.
