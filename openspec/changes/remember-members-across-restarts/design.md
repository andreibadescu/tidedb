# Design: remember the cluster's members across restarts

## Context

`Node::join` asks the configured seeds other than the node itself. A node that is its own seed
and has no other seed asks nobody and continues with its current view, which after a restart
holds only itself. Membership is in memory only; nothing about the other members survives a
restart except what the data itself implies.

## Decisions

**What is stored.** `members.json` holds every member state the node knows, as gossip carries
it (ID, peer and client address, generation, version, status, ring positions, left time) plus
the zone, which gossip carries beside the state. JSON keeps it readable for an operator.

**When it is written.** After each gossip round and after joining, the node compares a short
fingerprint of the list (ID, addresses, generation, status, zone of each member) with the last
one written, and writes the file (to a temporary name, then renamed) only when it differs.
Heartbeats change only the version, so a steady cluster does not rewrite the file. A version
that is stale on disk does no harm: gossip replaces it with any newer state.

**How it is used.** On start, before `join`, the node merges the stored states into its view
through the same path as gossip (`apply_gossip`), skipping its own entry. They are treated like
any gossiped state: alive until no heartbeat arrives for the failure timeout, replaced by newer
generations or versions, and `left` members stay `left`. A restarted seed therefore has its old
ring before it is ready, and its first gossip round reaches the other members. A node that
joins through a seed also loads the file, and the seed's reply brings it up to date.

**Failure handling.** A missing file is normal (first start). A damaged one is logged with its
path and ignored; the next write replaces it. Writing failures are logged at warning level and
retried after the next change.

## Risks

- **A member removed while this node was down** is loaded as it was; the other nodes still
  remember it as `left` for `--left-retention-secs` (3 days by default) and gossip that state.
  A node down for longer than that should be wiped before it rejoins anyway (the grace-period
  rule).
- **A member whose address changed** is first contacted at its old address, until its own
  gossip arrives.
