## 1. Members file

- [x] 1.1 Write `members.json` when the list of known members changes and merge it into the view before joining; verify with a cluster test (a restarted seed that nobody contacts has its three-node ring and writes at `quorum` to the real replicas), broken once (the file not loaded) to confirm it fails, and a test with a damaged file

## 2. Documentation

- [x] 2.1 Update docs/operations.md (data directory), docs/architecture.md (membership), docs/testing.md and the CHANGELOG

## Evidence

- PASS | Three nodes form a cluster | `tidedb-node/tests/membership.rs::three_nodes_form_a_cluster` (in `./check` at c026731) | unchanged behaviour: every node lists all three members `up`; each new node loads no stored members (first start) and joins through node 0
- PASS | Seed temporarily unavailable | `tidedb-node/tests/membership.rs::a_node_waits_for_an_unavailable_seed` (the same run) | unchanged behaviour: the node keeps retrying its only seed and joins once it is reachable
- PASS | Restarted seed keeps its view | `tidedb-node/tests/membership.rs::restarted_seed_keeps_its_view` (the same run); `tidedb-node/src/known_members.rs::members_round_trip_with_their_zones`, `::heartbeats_do_not_change_the_fingerprint`; mutation: the stored members not loaded at start; `scripts/vm-check k8s` at 5fbbbc3 | node 0 (its own and only seed) stores three members, all `up` (the file follows gossip rounds, so the test waits for that; an earlier version waited only for three members and once saw a member still `joining`, a ring of 2); nodes 1 and 2 stop calling it; it crashes and restarts: when ready its ring holds 3 nodes, and each of 100 keys written at `quorum` through it is on at least 2 of its 3 replicas (as node 1's ring places them). With the mutation the ring holds 1 node and the test fails; restored afterwards. The kind test that failed in CI run 49650895861 (3 acknowledged writes missing after the rolling restart) passed in the test VM: 10,362 writes acknowledged during the rollout, 0 missing
- PASS | Unreadable member file | `tidedb-node/tests/membership.rs::a_damaged_member_file_is_ignored` (the same run); `tidedb-node/src/known_members.rs::a_damaged_file_is_named_in_the_error` | node 1 restarted with a truncated `members.json` joins and the cluster converges; the file is rewritten with 3 members; the load error names `members.json` and says it cannot parse it
