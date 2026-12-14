# Testing

TideKV is tested at four levels. Every requirement scenario in the specification
(`openspec/specs/`; change history in `openspec/changes/archive/`) has at least one automated test, mapped
below.

## Levels

| Level | Where | What it gives |
|---|---|---|
| Unit tests | `#[cfg(test)]` modules in each crate | each component on its own: WAL framing, SSTable format, bloom filter, HLC, ring, membership merge rules, hint store, Merkle fingerprints |
| Model-based property test | `crates/tidekv-storage/tests/model.rs` | 256 random sequences of puts, deletes, flushes, compactions, restarts and crashes; the engine must agree with a plain in-memory map after every step |
| Cluster tests | `crates/tidekv-node/tests/*.rs` | several real nodes in one test process (`tests/common/cluster.rs`), with their own data directories and ports; nodes can be crashed (every task and connection dropped, nothing flushed), stopped, restarted, moved to new ports and cut off by a simulated network partition |
| Process tests | `crates/tidekv-node/tests/process.rs`, `crates/tidekv-cli/tests/cli.rs` | the real `tidekv-server` and `tidekv` binaries: flags and env vars, exit codes, JSON logs, SIGTERM |
| Chaos test | `crates/tidekv-node/tests/chaos.rs` (ignored by default) | 6 writers at `quorum` against 5 nodes while nodes are crashed and restarted at random for 20 s; afterwards every acknowledged write must read back with its value or a newer one |

Cluster tests wait for conditions with deadlines ("eventually within 10 s"), never with fixed
sleeps, and use fast timings: 50 ms gossip, 600 ms failure timeout.

## Running

```bash
scripts/verify.sh                                            # everything below except chaos
cargo test --workspace                                       # all tests, about 30 s
cargo test -p tidekv-node --test replication                 # one area
TIDEKV_TEST_LOG=debug cargo test -p tidekv-node --test hints # with node logs
cargo test -p tidekv-node --test chaos -- --ignored --nocapture
CHAOS_SEED=3694079485880957911 CHAOS_SECS=60 cargo test -p tidekv-node --test chaos -- --ignored --nocapture
```

## Tests that were checked to catch bugs

A test that cannot fail proves nothing. For the most important guarantees, the code was
temporarily broken on purpose (a "mutation") to confirm the test fails, then restored:

| Guarantee | Mutation | Result |
|---|---|---|
| Purging a tombstone never brings data back | skip the "is an older value hidden in another file?" check | property test fails |
| Causal writes win despite clock skew | replicas stop advancing their clock on received writes | `a_replica_with_a_slow_clock_still_orders_causal_writes` fails |
| Reads fix stale replicas | disable read repair | `read_repair_fixes_a_stale_replica` fails |
| A joining node has its data before serving reads | skip streaming during the join | `a_new_node_streams_its_data...` fails (788 keys missing) |
| Repair never re-sends data to former owners | remove the ownership filter | `repair_never_pushes_keys_to_a_node_that_does_not_replicate_them` fails |

Two of these checks found real problems in the tests themselves (the first property test
version could not reach the purge path, and the clock-skew harness was not passing the
clocks). Both were fixed before the guarantee counted as tested.

The chaos test passed three runs in a row with seeds 6719871727464420730,
10966628033578208827 and 3694079485880957911 (13–15 crashes and stops per run, about 200,000
write attempts, all acknowledged writes read back).

## Scenario coverage

Test names are `file::test`. Files are under `crates/<crate>/` (`src/...` = unit test module,
`tests/...` = integration test).

### storage-engine

| Scenario | Test |
|---|---|
| Store and read a record | `tidekv-storage/src/engine.rs::store_read_overwrite_and_delete` |
| Reject oversized key or value | `tidekv-storage/src/engine.rs::rejects_invalid_records`, `tidekv-types/src/record.rs::size_limits` |
| Out-of-order writes | `tidekv-storage/src/memtable.rs::out_of_order_writes_keep_the_newest`, `src/engine.rs::older_versions_in_newer_files_do_not_win` |
| Newer write replaces older | `tidekv-storage/src/memtable.rs::newer_write_replaces_older` |
| Read after delete | `tidekv-storage/src/engine.rs::store_read_overwrite_and_delete` |
| Write after delete | `tidekv-storage/src/engine.rs::store_read_overwrite_and_delete`, `src/memtable.rs::tombstones_hide_older_and_yield_to_newer` |
| Crash after acknowledgement | `tidekv-storage/src/engine.rs::crash_after_acknowledgement_loses_nothing` |
| Torn final log record | `tidekv-storage/src/engine.rs::torn_wal_record_is_ignored_on_recovery`, `src/wal.rs::truncated_tail_is_ignored` |
| Corrupt data file | `tidekv-storage/src/engine.rs::corrupt_sstable_stops_startup_naming_the_file`, `src/sstable.rs::flipped_byte_is_a_checksum_error_naming_the_file` |
| Data survives flush and restart | `tidekv-storage/src/engine.rs::data_survives_flush_and_restart` |
| Missing key (bloom filters) | `tidekv-storage/src/engine.rs::missing_keys_mostly_skip_sstables`, `src/bloom.rs::no_false_negatives_and_about_one_percent_false_positives` |
| Compaction keeps latest values | `tidekv-storage/src/engine.rs::compaction_keeps_latest_values_and_reduces_files` |
| Expired tombstone is purged | `tidekv-storage/src/engine.rs::tombstones_are_purged_only_after_the_grace_period` |
| Recent tombstone is kept | `tidekv-storage/src/engine.rs::tombstones_are_purged_only_after_the_grace_period` |
| Iterate a hash range | `tidekv-storage/src/engine.rs::scan_range_returns_newest_versions_in_range` |
| (all of the above, combined) | `tidekv-storage/tests/model.rs::engine_matches_model` |

### cluster-membership

| Scenario | Test |
|---|---|
| Restart keeps identity | `tidekv-node/src/identity.rs::restart_keeps_identity_and_bumps_generation`, `tests/api.rs::data_survives_crash_and_restart` |
| Wrong cluster | `tidekv-node/tests/process.rs::wrong_cluster_name_is_refused` |
| Three nodes form a cluster | `tidekv-node/tests/membership.rs::three_nodes_form_a_cluster` |
| Seed temporarily unavailable | `tidekv-node/tests/membership.rs::a_node_waits_for_an_unavailable_seed` |
| Indirect discovery | `tidekv-node/tests/membership.rs::members_are_discovered_indirectly_through_gossip` |
| Peer crashes | `tidekv-node/tests/membership.rs::crashed_peer_is_marked_down_and_up_again_after_restart` |
| Peer recovers | `tidekv-node/tests/membership.rs::crashed_peer_is_marked_down_and_up_again_after_restart` |
| Address change | `tidekv-node/tests/membership.rs::restart_with_a_new_address_is_picked_up`, `tests/replication.rs::writes_reach_a_replica_at_its_new_address` |
| Decommission a node | `tidekv-node/tests/topology.rs::decommission_hands_data_over_and_leaves` |
| Replace a dead node | `tidekv-node/tests/topology.rs::a_dead_node_is_replaced_and_replication_restored` |

### data-partitioning

| Scenario | Test |
|---|---|
| Deterministic placement | `tidekv-node/src/ring.rs::placement_is_deterministic` |
| Three distinct replicas | `tidekv-node/src/ring.rs::replica_lists_hold_distinct_nodes` |
| Small cluster | `tidekv-node/src/ring.rs::small_cluster_uses_every_node` |
| Balance check | `tidekv-node/src/ring.rs::keys_spread_evenly`, `ring_shares_stay_within_30_percent_of_average_for_many_clusters` |
| Adding a node | `tidekv-node/src/ring.rs::adding_a_node_moves_only_keys_it_takes_over` |
| Mismatched replication factor | `tidekv-node/tests/membership.rs::mismatched_replication_factor_is_refused` |

### replication

| Scenario | Test |
|---|---|
| Request to a non-replica | `tidekv-node/tests/replication.rs::any_node_coordinates_even_when_it_is_not_a_replica` |
| Quorum write with one replica down | `tidekv-node/tests/replication.rs::quorum_write_succeeds_with_one_replica_down` |
| All write with one replica down | `tidekv-node/tests/replication.rs::all_write_fails_with_one_replica_down_and_says_why` |
| One read with two replicas down | `tidekv-node/tests/replication.rs::read_at_one_succeeds_with_two_replicas_down` |
| Quorum write then quorum read | `tidekv-node/tests/replication.rs::quorum_read_after_quorum_write_sees_it_through_every_node` |
| Clock moves backwards | `tidekv-types/src/hlc.rs::clock_moving_backwards_still_increases` |
| Causal order across nodes | `tidekv-node/tests/replication.rs::a_replica_with_a_slow_clock_still_orders_causal_writes` |
| Concurrent writes converge | `tidekv-node/tests/replication.rs::concurrent_writes_converge_on_the_newest` |
| Missed write is delivered after recovery | `tidekv-node/tests/hints.rs::missed_write_is_delivered_after_recovery` |
| Hints survive coordinator restart | `tidekv-node/tests/hints.rs::hints_survive_a_coordinator_restart` |
| Stale replica is fixed by a read | `tidekv-node/tests/replication.rs::read_repair_fixes_a_stale_replica` |
| Delete while a replica is down | `tidekv-node/tests/hints.rs::delete_while_a_replica_is_down_stays_deleted` |

### anti-entropy-repair

| Scenario | Test |
|---|---|
| Identical replicas | `tidekv-node/tests/repair.rs::identical_replicas_transfer_nothing` |
| One key differs | `tidekv-node/tests/repair.rs::one_differing_key_is_repaired_with_a_tiny_transfer` |
| Lost hint is repaired | `tidekv-node/tests/repair.rs::periodic_repair_fixes_a_write_whose_hint_was_lost` |
| Manual repair | `tidekv-node/tests/repair.rs::one_differing_key_is_repaired_with_a_tiny_transfer`, `tidekv-cli/tests/cli.rs::cluster_repair_and_cleanup_report_results` |
| New node gets its data | `tidekv-node/tests/topology.rs::a_new_node_streams_its_data_and_reads_stay_correct_during_the_join` |
| Delete reaches a lagging replica | `tidekv-node/tests/repair.rs::repair_delivers_a_missed_delete` |
| Cleanup after a node joins | `tidekv-node/tests/repair.rs::cleanup_after_a_join_drops_only_unowned_data` |

### client-api

| Scenario | Test |
|---|---|
| Successful put | `tidekv-node/tests/api.rs::put_get_delete_round_trip` |
| Existing key | `tidekv-node/tests/api.rs::put_get_delete_round_trip` |
| Missing key | `tidekv-node/tests/api.rs::missing_key_is_404_and_delete_of_missing_key_succeeds` |
| Delete then get | `tidekv-node/tests/api.rs::put_get_delete_round_trip` |
| Invalid consistency level | `tidekv-node/tests/api.rs::invalid_consistency_lists_allowed_values` |
| Not enough replicas | `tidekv-node/tests/replication.rs::all_write_fails_with_one_replica_down_and_says_why` |
| Inspect a three-node cluster | `tidekv-node/tests/membership.rs::cluster_status_lists_all_members_with_shares_adding_up_to_100` |
| Remove a live node | `tidekv-node/tests/topology.rs::removing_a_live_node_is_refused` |
| Readiness during startup | `tidekv-node/tests/api.rs::readiness_during_recovery` |

### cli-client

| Scenario | Test |
|---|---|
| Node unreachable | `tidekv-cli/tests/cli.rs::unreachable_node_exits_with_code_1_and_names_the_address` |
| Round trip | `tidekv-cli/tests/cli.rs::put_get_delete_round_trip` |
| Missing key | `tidekv-cli/tests/cli.rs::missing_key_exits_with_code_2` |
| Status table | `tidekv-cli/tests/cli.rs::cluster_status_shows_one_row_per_node` |
| Write benchmark | `tidekv-cli/tests/cli.rs::bench_reports_throughput_latency_and_errors` |

### node-runtime

| Scenario | Test |
|---|---|
| Environment configuration | `tidekv-node/src/config.rs::environment_configures_and_flags_override`, `tests/process.rs::environment_configures_listen_address_and_flag_overrides_it` |
| Flag overrides environment | same as above |
| Bad replication factor | `tidekv-node/tests/process.rs::invalid_replication_factor_fails_fast`, `src/config.rs::invalid_values_name_the_setting` |
| JSON logs | `tidekv-node/tests/process.rs::json_logs_have_the_required_fields` |
| SIGTERM during traffic | `tidekv-node/tests/process.rs::sigterm_during_writes_loses_no_acknowledged_write` |

The configuration reference in `docs/operations.md` is checked against `tidekv-server --help`
by `tidekv-node/tests/process.rs::configuration_reference_matches_the_binary`.

## Deployment and observability scenarios

These come from the `add-deployment-and-observability` change (archived). Some are verified by scripts
rather than `cargo test`, because they need Docker or Kubernetes. Every script was run on
2026-12-14 and is part of CI (see `docs/deployment.md`).

### metrics

| Scenario | Verification |
|---|---|
| Scrape a running node | `tidekv-node/tests/metrics.rs::requests_are_counted_by_outcome_and_the_format_is_valid` (format check), plus `promtool check metrics` on a real scrape |
| Scrape during startup | `tidekv-node/tests/metrics.rs::metrics_are_served_during_startup` |
| Requests are counted by outcome | `tidekv-node/tests/metrics.rs::requests_are_counted_by_outcome_and_the_format_is_valid` |
| Hints are visible while a replica is down | `tidekv-node/tests/metrics.rs::hints_and_down_peers_are_visible` |
| A down peer is visible | `tidekv-node/tests/metrics.rs::hints_and_down_peers_are_visible` |
| Flushes are counted | `tidekv-node/tests/metrics.rs::flushes_and_disk_size_are_visible` |

### container-image

| Scenario | Verification |
|---|---|
| Build from a clean checkout | `docker buildx build .` (CI `image` job) |
| Non-root with a read-only root filesystem | `scripts/check-image.sh` step 2 |
| Missing advertise address | `scripts/check-image.sh` step 1 |
| Health status | `scripts/check-image.sh` step 2 |
| Graceful stop keeps data | `scripts/check-image.sh` step 3 |
| Image size | `scripts/check-image.sh` step 4 |

### local-deployment

| Scenario | Verification |
|---|---|
| Cluster forms | `scripts/check-compose.sh` |
| Targets and dashboard | `scripts/check-compose.sh` |
| Stop a node | `scripts/check-compose.sh` (failure demo) |

### monitoring

| Scenario | Verification |
|---|---|
| Queries reference real metrics | `scripts/check-monitoring.sh` |
| Rules are valid | `promtool check rules` (CI `helm` job) |
| Node down alert fires | `scripts/check-compose.sh` (waits for `TideKVNodeDown` to fire) |

### kubernetes-deployment

| Scenario | Verification |
|---|---|
| Install three replicas | `scripts/k8s-e2e.sh` (install + `helm test`) |
| Deleted pod recovers | `scripts/k8s-e2e.sh` ("delete a pod while writing at quorum") |
| Restart under load | `scripts/k8s-e2e.sh` ("rolling restart under load") |
| Scale out and back in | `scripts/k8s-e2e.sh` (scale to 4, `scripts/k8s-scale-down.sh` to 3) |
| Rendered security settings | CI `helm` job ("render with every optional feature") |
| Optional operator resources | CI `helm` job ("render with every optional feature") |

### ci-pipeline

| Scenario | Verification |
|---|---|
| Lint failure blocks a pull request | CI `check` job runs clippy with `-D warnings` |
| Image is scanned | CI `image` job (Trivy); the same scan run locally found 7 issues, fixed to 0 |
| Chart tested on kind | CI `e2e` job runs `scripts/k8s-e2e.sh` |
| Tag release | CI `image` job (`docker/metadata-action` semver tags, push on `v*`). Cannot be exercised without a GitHub remote |
| Workflow lint | `actionlint` from its pinned image; every `uses:` is SHA-pinned |
| Scheduled run | CI `chaos` job (cron) |

### cli-client and cluster-membership (additions)

| Scenario | Verification |
|---|---|
| Ready node (`tidekv health`) | `tidekv-cli/tests/cli.rs::health_reports_ready_or_fails` |
| Node not reachable (`tidekv health`) | `tidekv-cli/tests/cli.rs::health_reports_ready_or_fails` |
| Decommissioned node restarted | `tidekv-node/tests/topology.rs::a_decommissioned_node_that_restarts_stays_idle` |
