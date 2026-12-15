# Testing

TideDB is tested at five levels. Every requirement scenario in the specification
(`openspec/specs/`; change history in `openspec/changes/archive/`) has at least one automated test, mapped
below.

## Levels

| Level | Where | What it gives |
|---|---|---|
| Unit tests | `#[cfg(test)]` modules in each crate | each component on its own: WAL framing, SSTable format, bloom filter, HLC, ring, membership merge rules, hint store, Merkle fingerprints |
| Model-based property test | `crates/tidedb-storage/tests/model.rs` | 256 random sequences of puts, deletes, flushes, compactions, restarts and crashes; the engine must agree with a plain in-memory map after every step |
| Cluster tests | `crates/tidedb-node/tests/*.rs` | several real nodes in one test process (`tests/common/cluster.rs`), with their own data directories and ports; nodes can be crashed (every task and connection dropped, nothing flushed), stopped, restarted, moved to new ports and cut off by a simulated network partition |
| Process tests | `crates/tidedb-node/tests/process.rs`, `crates/tidedb-cli/tests/cli.rs` | the real `tidedb-server` and `tidedb` binaries: flags and env vars, exit codes, JSON logs, SIGTERM |
| Operator tests | `crates/tidedb-operator/src/plan.rs` (decision rules), `crates/tidedb-operator/tests/operator.rs`, `tests/reference.rs` | the operator's real reconcile loop and HTTP client against real in-process nodes, with an in-memory Kubernetes API: lowering the fake StatefulSet stops the highest nodes, raising it starts new ones, each pod keeps its data directory until the operator deletes its volume claims, and, like the API server, the fake refuses writes based on an old `resourceVersion`; hooks act as another writer between the operator's read and its write. The health endpoints are tested over HTTP |
| Chaos test | `crates/tidedb-node/tests/chaos.rs` (ignored by default) | 6 writers at `quorum` against 5 nodes while nodes are crashed and restarted at random for 20 s; afterwards every acknowledged write must read back with its value or a newer one |

Cluster tests wait for conditions with deadlines ("eventually within 10 s"), never with fixed
sleeps, and use fast timings: 50 ms gossip, 600 ms failure timeout.

## Running

Tests run in the development container (`scripts/dev`, see the README's Development section),
which passes `TIDEDB_TEST_LOG`, `CHAOS_SEED` and `CHAOS_SECS` through.

```bash
scripts/dev ./check                                                      # every check and test except chaos
scripts/dev cargo test --workspace                                       # all tests, about 20 s
scripts/dev cargo test -p tidedb-node --test replication                 # one area
TIDEDB_TEST_LOG=debug scripts/dev cargo test -p tidedb-node --test hints # with node logs
scripts/dev cargo test -p tidedb-node --test chaos -- --ignored --nocapture
CHAOS_SEED=3694079485880957911 CHAOS_SECS=60 scripts/dev cargo test -p tidedb-node --test chaos -- --ignored --nocapture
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
| Only nodes with a certificate from the cluster's CA reach the peer API | accept peer connections without a client certificate | `peer_api_refuses_a_client_without_a_certificate` fails |
| A token can only do what its role allows | the role check never refuses a known token | `roles_limit_what_a_token_can_do` fails ("monitor get should be refused") |
| A TLS key readable by the group is refused | the permission check looks only at other users' bits | `key_permission_rule`, `a_key_other_users_can_read_is_refused` and the process test fail (the node starts with a `0640` key) |
| `tidedb certs --days` stays between 1 and 36500 | the bounds widened to 0 to 36501 | `certificate_validity_must_be_between_1_and_36500_days` fails at `--days 0` |
| A token file its group may change is refused | the mode check looks only at other users' write bit | `a_token_file_others_may_change_is_refused` and `reload_uses_valid_changes_and_ignores_broken_ones` fail at mode `0664`; the process test fails ("the node kept running instead of refusing to start") |
| Only `GET` and `HEAD` reach the health probes without a token | the probe paths are open for every method | `other_methods_on_the_health_paths_need_a_token` fails (`405` instead of `401`) |
| A decommission finishes when its client disconnects | the request handler runs the decommission itself | `a_decommission_finishes_when_its_client_disconnects` fails (the node never becomes `left`) and `a_repeated_decommission_request_waits_for_the_running_one` fails ("node is leaving") |
| The operator decommissions a node before removing its pod | scale-in lowers the StatefulSet straight to `spec.replicas` | `scale_in_by_one` fails (the removed node is not `left` on node 0) and 6 more operator tests fail |
| The operator's pods are never selected by the nodes' Services | the operator gets the nodes' name label | `scripts/check-chart.sh` fails |
| The operator never records a decommission from a stale read of the resource | the status write uses the version read again just before writing (last writer wins) | `a_resource_changed_during_a_pass_is_not_acted_on` fails (the pass goes on instead of looking again) |
| The operator never overwrites someone else's replica count | the scale uses the StatefulSet's version read again just before writing | `a_statefulset_changed_during_a_pass_is_not_overwritten` fails (the StatefulSet has 3 replicas instead of the other writer's 5) |
| The operator deletes the claims the StatefulSet's templates name, and no other | the claims are listed for the template `data` whatever the StatefulSet says | `claims_follow_the_statefulset_templates` fails (it deletes `data-tidedb-3`, keeps `store-` and `logs-tidedb-3`, and never settles) |
| Every dependency licence is on the allow-list | `Zlib` removed from `deny.toml` | `cargo deny check licenses` fails, naming `foldhash` |
| A snapshot holds every acknowledged write | the snapshot skips the flush | `snapshot_holds_every_acknowledged_write` fails (2 SSTables instead of 3) and so does `merged_snapshots_keep_the_newest_version` |
| A snapshot outlives compaction | symbolic links instead of hard links | `snapshot_outlives_compaction` fails (the snapshot cannot open its SSTables once compaction deleted them) |
| Writes after a restore win over restored data | the load does not move the coordinator's clock | `loaded_records_keep_their_timestamps` fails (the later write gets an older timestamp than the loaded record) |
| A damaged backup is never loaded | the restore checks only file sizes, not SHA-256 | `damaged_backup_is_refused` fails (the restore stops later, at the SSTable checksum, without naming the SHA-256 mismatch) |
| A crafted `backup.json` never makes a restore read or write outside the backup | the name checks (`check_backup`) return at once; the containment check skipped too | `crafted_backup_json_is_refused_from_object_storage` fails (the downloaded object is written to `escaped/MANIFEST` outside `--work-dir`); with both, `crafted_backup_json_is_refused_in_a_directory` fails (the error prints the SHA-256 of a file outside the backup) |
| A backup directory cannot link to files outside it | the containment check skipped | `crafted_backup_json_is_refused_in_a_directory` (the linked node directory) and `restore_reads_only_inside_the_backup` fail |
| Every SSTable a restore loads was checked | the MANIFEST-against-`backup.json` check finds nothing | `sstable_missing_from_backup_json_is_refused` fails (the restore goes on to load) |
| Crafted names from a node never make a snapshot write outside DEST | no node ID check and no file-list check | `snapshot_refuses_crafted_names_from_a_node` fails (exit 0, `escaped/MANIFEST` written outside DEST) |
| `--s3-endpoint` carries nothing unsigned | the query check removed | `endpoint_is_scheme_host_and_port_only` fails on `https://s3.example.com/?x-id=1` |
| Object storage requests are correctly signed | `x-amz-content-sha256` left out of the signed headers | `cluster_snapshot_to_object_storage` fails (the test server answers `403 SignatureDoesNotMatch`) |
| The image can reach HTTPS object storage | the image built without `ca-certificates` | `scripts/check-image.sh` step 7 fails ("No CA certificates were loaded from the system") |
| A storage page starts at the right SSTable block | the start block off by one (the block after the one holding the start position) | `pages_cover_a_range` and the model-based property test fail |
| A storage page continues after its start position | the SSTable iterator ignores the start position | `pages_cover_a_range` and the property test fail ("a page went back") |
| A storage page cut short in a memtable ends there | the memtable's cut ignored | `pages_cover_a_range` and the property test fail |
| Each key's copies go to different zones | the first pass of the walk ignores zones (every node its own zone) | `copies_land_in_different_zones` and `fewer_zones_than_copies_still_gives_n_nodes` fail |
| Fewer zones than copies still gives N nodes | the second pass of the walk skipped | `fewer_zones_than_copies_still_gives_n_nodes`, `placement_without_zones_is_unchanged` and 3 older ring tests fail |
| Zones reach every node | gossip messages send empty zones | `zones_reach_every_node`, `losing_a_zone_keeps_every_key_readable` and `adding_a_zone_to_a_running_cluster` fail (nodes other than the seed place keys without the zones) |
| A zone, once known, is kept | a newer state without a zone replaces the known one | `known_zones_are_kept_and_rebuild_the_ring` (now `known_locations_are_kept_and_rebuild_the_ring`) fails |
| A restarted seed writes to its real replicas | the stored members not loaded at start | `restarted_seed_keeps_its_view` fails (the restarted seed's ring has 1 node instead of 3) |
| A member state without ring positions is not merged | the empty-tokens check in `Membership::merge` removed | `states_without_ring_positions_are_ignored` fails (the new member without tokens is in the view) |
| A damaged member file is not merged | `load` skips the duplicate-member check, or (separately) the empty-tokens check | `a_member_listed_twice_or_without_tokens_is_refused` fails at the matching assertion |
| Messages from 0.2 nodes are read | the added field passes decoding errors on instead of reading "no zones" | `messages_from_0_2_nodes_read_without_zones` (now `..._without_locations`) fails |
| Each region holds its own copies | a region's zone walk not limited to its own nodes | `copies_per_region`, `same_number_of_copies_in_each_region` and `membership_changes_with_regions_replace_at_most_one_member` fail |
| Only a missing field marks a 0.2 sender | every decoding error of the added field read as "missing" | `an_unreadable_trailing_field_is_not_a_0_2_sender` fails |
| `local_quorum` waits only for the coordinator's region | `local_quorum` counts every replica, like `quorum` | `local_quorum_counts_only_the_coordinators_region`, `local_quorum_keeps_working_without_the_other_region` (503, 4 replicas required, 3 answered) and `a_slow_region_does_not_delay_local_quorum` (3.0 s) fail |
| A storage page always makes progress | the byte limit of 0 not raised to 1 | `zero_limits_still_make_progress` fails (an empty page with "more follows") |
| A replica answer cut short hides no key | the coordinator's merge ignores "more follows" | `merge_stops_at_a_short_answer`, `short_replica_answer_hides_no_key` (11 of the 20 live large keys missing), `scan_visits_every_key_once` (818 of 900 keys) and `scan_resumes_after_a_node_joins` (583 of 600) fail |

Two of these checks found real problems in the tests themselves (the first property test
version could not reach the purge path, and the clock-skew harness was not passing the
clocks). Both were fixed before the guarantee counted as tested.

The chaos test passed three runs in a row with seeds 6719871727464420730,
10966628033578208827 and 3694079485880957911 (13–15 crashes and stops per run, about 200,000
write attempts, all acknowledged writes read back). On GitHub Actions (manual run of the nightly
job, 120 s, seed 1331742379350715915) it survived 77 crashes and stops with 954,433 acknowledged
writes, and all of them read back correctly.

## Scenario coverage

Test names are `file::test`. Files are under `crates/<crate>/` (`src/...` = unit test module,
`tests/...` = integration test).

### storage-engine

| Scenario | Test |
|---|---|
| Store and read a record | `tidedb-storage/src/engine.rs::store_read_overwrite_and_delete` |
| Reject oversized key or value | `tidedb-storage/src/engine.rs::rejects_invalid_records`, `tidedb-types/src/record.rs::size_limits` |
| Out-of-order writes | `tidedb-storage/src/memtable.rs::out_of_order_writes_keep_the_newest`, `src/engine.rs::older_versions_in_newer_files_do_not_win` |
| Newer write replaces older | `tidedb-storage/src/memtable.rs::newer_write_replaces_older` |
| Read after delete | `tidedb-storage/src/engine.rs::store_read_overwrite_and_delete` |
| Write after delete | `tidedb-storage/src/engine.rs::store_read_overwrite_and_delete`, `src/memtable.rs::tombstones_hide_older_and_yield_to_newer` |
| Crash after acknowledgement | `tidedb-storage/src/engine.rs::crash_after_acknowledgement_loses_nothing` |
| Torn final log record | `tidedb-storage/src/engine.rs::torn_wal_record_is_ignored_on_recovery`, `src/wal.rs::truncated_tail_is_ignored` |
| Corrupt data file | `tidedb-storage/src/engine.rs::corrupt_sstable_stops_startup_naming_the_file`, `src/sstable.rs::flipped_byte_is_a_checksum_error_naming_the_file` |
| Data survives flush and restart | `tidedb-storage/src/engine.rs::data_survives_flush_and_restart` |
| Missing key (bloom filters) | `tidedb-storage/src/engine.rs::missing_keys_mostly_skip_sstables`, `src/bloom.rs::no_false_negatives_and_about_one_percent_false_positives` |
| Compaction keeps latest values | `tidedb-storage/src/engine.rs::compaction_keeps_latest_values_and_reduces_files` |
| Expired tombstone is purged | `tidedb-storage/src/engine.rs::tombstones_are_purged_only_after_the_grace_period` |
| Recent tombstone is kept | `tidedb-storage/src/engine.rs::tombstones_are_purged_only_after_the_grace_period` |
| Iterate a hash range | `tidedb-storage/src/engine.rs::scan_range_returns_newest_versions_in_range` |
| (all of the above, combined) | `tidedb-storage/tests/model.rs::engine_matches_model` |

### cluster-membership

| Scenario | Test |
|---|---|
| Restart keeps identity | `tidedb-node/src/identity.rs::restart_keeps_identity_and_bumps_generation`, `tests/api.rs::data_survives_crash_and_restart` |
| Wrong cluster | `tidedb-node/tests/process.rs::wrong_cluster_name_is_refused` |
| Three nodes form a cluster | `tidedb-node/tests/membership.rs::three_nodes_form_a_cluster` |
| Seed temporarily unavailable | `tidedb-node/tests/membership.rs::a_node_waits_for_an_unavailable_seed` |
| Indirect discovery | `tidedb-node/tests/membership.rs::members_are_discovered_indirectly_through_gossip` |
| Peer crashes | `tidedb-node/tests/membership.rs::crashed_peer_is_marked_down_and_up_again_after_restart` |
| Peer recovers | `tidedb-node/tests/membership.rs::crashed_peer_is_marked_down_and_up_again_after_restart` |
| Address change | `tidedb-node/tests/membership.rs::restart_with_a_new_address_is_picked_up`, `tests/replication.rs::writes_reach_a_replica_at_its_new_address` |
| Decommission a node | `tidedb-node/tests/topology.rs::decommission_hands_data_over_and_leaves` |
| Replace a dead node | `tidedb-node/tests/topology.rs::a_dead_node_is_replaced_and_replication_restored` |

### data-partitioning

| Scenario | Test |
|---|---|
| Deterministic placement | `tidedb-node/src/ring.rs::placement_is_deterministic` |
| Three distinct replicas | `tidedb-node/src/ring.rs::replica_lists_hold_distinct_nodes` |
| Small cluster | `tidedb-node/src/ring.rs::small_cluster_uses_every_node` |
| Balance check | `tidedb-node/src/ring.rs::keys_spread_evenly`, `ring_shares_stay_within_30_percent_of_average_for_many_clusters` |
| Adding a node | `tidedb-node/src/ring.rs::adding_a_node_moves_only_keys_it_takes_over` |
| Mismatched replication factor | `tidedb-node/tests/membership.rs::mismatched_replication_factor_is_refused` |

### replication

| Scenario | Test |
|---|---|
| Request to a non-replica | `tidedb-node/tests/replication.rs::any_node_coordinates_even_when_it_is_not_a_replica` |
| Quorum write with one replica down | `tidedb-node/tests/replication.rs::quorum_write_succeeds_with_one_replica_down` |
| All write with one replica down | `tidedb-node/tests/replication.rs::all_write_fails_with_one_replica_down_and_says_why` |
| One read with two replicas down | `tidedb-node/tests/replication.rs::read_at_one_succeeds_with_two_replicas_down` |
| Quorum write then quorum read | `tidedb-node/tests/replication.rs::quorum_read_after_quorum_write_sees_it_through_every_node` |
| Clock moves backwards | `tidedb-types/src/hlc.rs::clock_moving_backwards_still_increases` |
| Causal order across nodes | `tidedb-node/tests/replication.rs::a_replica_with_a_slow_clock_still_orders_causal_writes` |
| Concurrent writes converge | `tidedb-node/tests/replication.rs::concurrent_writes_converge_on_the_newest` |
| Missed write is delivered after recovery | `tidedb-node/tests/hints.rs::missed_write_is_delivered_after_recovery` |
| Hints survive coordinator restart | `tidedb-node/tests/hints.rs::hints_survive_a_coordinator_restart` |
| Stale replica is fixed by a read | `tidedb-node/tests/replication.rs::read_repair_fixes_a_stale_replica` |
| Delete while a replica is down | `tidedb-node/tests/hints.rs::delete_while_a_replica_is_down_stays_deleted` |

### anti-entropy-repair

| Scenario | Test |
|---|---|
| Identical replicas | `tidedb-node/tests/repair.rs::identical_replicas_transfer_nothing` |
| One key differs | `tidedb-node/tests/repair.rs::one_differing_key_is_repaired_with_a_tiny_transfer` |
| Lost hint is repaired | `tidedb-node/tests/repair.rs::periodic_repair_fixes_a_write_whose_hint_was_lost` |
| Manual repair | `tidedb-node/tests/repair.rs::one_differing_key_is_repaired_with_a_tiny_transfer`, `tidedb-cli/tests/cli.rs::cluster_repair_and_cleanup_report_results` |
| New node gets its data | `tidedb-node/tests/topology.rs::a_new_node_streams_its_data_and_reads_stay_correct_during_the_join` |
| Delete reaches a lagging replica | `tidedb-node/tests/repair.rs::repair_delivers_a_missed_delete` |
| Cleanup after a node joins | `tidedb-node/tests/repair.rs::cleanup_after_a_join_drops_only_unowned_data` |

### client-api

| Scenario | Test |
|---|---|
| Successful put | `tidedb-node/tests/api.rs::put_get_delete_round_trip` |
| Existing key | `tidedb-node/tests/api.rs::put_get_delete_round_trip` |
| Missing key | `tidedb-node/tests/api.rs::missing_key_is_404_and_delete_of_missing_key_succeeds` |
| Delete then get | `tidedb-node/tests/api.rs::put_get_delete_round_trip` |
| Invalid consistency level | `tidedb-node/tests/api.rs::invalid_consistency_lists_allowed_values` |
| Not enough replicas | `tidedb-node/tests/replication.rs::all_write_fails_with_one_replica_down_and_says_why` |
| Inspect a three-node cluster | `tidedb-node/tests/membership.rs::cluster_status_lists_all_members_with_shares_adding_up_to_100` |
| Remove a live node | `tidedb-node/tests/topology.rs::removing_a_live_node_is_refused` |
| Readiness during startup | `tidedb-node/tests/api.rs::readiness_during_recovery` |

### cli-client

| Scenario | Test |
|---|---|
| Node unreachable | `tidedb-cli/tests/cli.rs::unreachable_node_exits_with_code_1_and_names_the_address` |
| Round trip | `tidedb-cli/tests/cli.rs::put_get_delete_round_trip` |
| Missing key | `tidedb-cli/tests/cli.rs::missing_key_exits_with_code_2` |
| Status table | `tidedb-cli/tests/cli.rs::cluster_status_shows_one_row_per_node` |
| Write benchmark | `tidedb-cli/tests/cli.rs::bench_reports_throughput_latency_and_errors` |

### node-runtime

| Scenario | Test |
|---|---|
| Environment configuration | `tidedb-node/src/config.rs::environment_configures_and_flags_override`, `tests/process.rs::environment_configures_listen_address_and_flag_overrides_it` |
| Flag overrides environment | same as above |
| Bad replication factor | `tidedb-node/tests/process.rs::invalid_replication_factor_fails_fast`, `src/config.rs::invalid_values_name_the_setting` |
| JSON logs | `tidedb-node/tests/process.rs::json_logs_have_the_required_fields` |
| SIGTERM during traffic | `tidedb-node/tests/process.rs::sigterm_during_writes_loses_no_acknowledged_write` |

The configuration reference in `docs/operations.md` is checked against `tidedb-server --help`
by `tidedb-node/tests/process.rs::configuration_reference_matches_the_binary`.

## Deployment and observability scenarios

These come from the `add-deployment-and-observability` change (archived). Some are verified by scripts
rather than `cargo test`, because they need Docker or Kubernetes. Every script was run on
2026-12-14; the kind test is part of CI (see `docs/deployment.md`), and locally the compose and
kind checks run in the disposable test VM (`scripts/vm-check compose | k8s`; the backup check
with `scripts/vm-check backup`).

### metrics

| Scenario | Verification |
|---|---|
| Scrape a running node | `tidedb-node/tests/metrics.rs::requests_are_counted_by_outcome_and_the_format_is_valid` (format check), plus `promtool check metrics` on a real scrape |
| Scrape during startup | `tidedb-node/tests/metrics.rs::metrics_are_served_during_startup` |
| Requests are counted by outcome | `tidedb-node/tests/metrics.rs::requests_are_counted_by_outcome_and_the_format_is_valid` |
| Hints are visible while a replica is down | `tidedb-node/tests/metrics.rs::hints_and_down_peers_are_visible` |
| A down peer is visible | `tidedb-node/tests/metrics.rs::hints_and_down_peers_are_visible` |
| Flushes are counted | `tidedb-node/tests/metrics.rs::flushes_and_disk_size_are_visible` |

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
| Node down alert fires | `scripts/check-compose.sh` (waits for `TideDBNodeDown` to fire) |

### kubernetes-deployment

| Scenario | Verification |
|---|---|
| Install three replicas | `scripts/k8s-e2e.sh` (install + `helm test`) |
| Deleted pod recovers | `scripts/k8s-e2e.sh` ("delete a pod while writing at quorum") |
| Restart under load | `scripts/k8s-e2e.sh` ("rolling restart under load") |
| Scale out and back in | `scripts/k8s-e2e.sh` (scale to 4, `scripts/k8s-scale-down.sh` to 3) |
| Rendered security settings | `scripts/check-chart.sh` (in `./check` and the CI `helm` job) |
| Optional operator resources | `scripts/check-chart.sh` |

### ci-pipeline

| Scenario | Verification |
|---|---|
| Lint failure blocks a pull request | CI `check` job runs clippy with `-D warnings` |
| Image is scanned | CI `image` job (Trivy); the same scan run locally found 7 issues, fixed to 0 |
| Chart tested on kind | CI `e2e` jobs run `scripts/k8s-e2e.sh`, without and with `--tls` |
| Tag release | CI `image` job (`docker/metadata-action` semver tags, push on `v*`). Cannot be exercised without a GitHub remote |
| Workflow lint | `actionlint` from its pinned image; every `uses:` is SHA-pinned |
| Scheduled run | CI `chaos` job (cron) |

### cli-client and cluster-membership (additions)

| Scenario | Verification |
|---|---|
| Ready node (`tidedb health`) | `tidedb-cli/tests/cli.rs::health_reports_ready_or_fails` |
| Node not reachable (`tidedb health`) | `tidedb-cli/tests/cli.rs::health_reports_ready_or_fails` |
| Decommissioned node restarted | `tidedb-node/tests/topology.rs::a_decommissioned_node_that_restarts_stays_idle` |

## TLS scenarios

These come from the `add-tls` change. The cluster tests use certificates from a test CA
(`tidedb-node/tests/common/certs.rs`); the CLI tests create theirs with `tidedb certs`.

### transport-security

| Scenario | Test |
|---|---|
| Plain text by default | `tidedb-node/tests/tls.rs::plain_http_by_default`, `src/config.rs::tls_modes_require_their_files` |
| Missing TLS file setting rejected | `tidedb-node/tests/process.rs::tls_mode_without_its_files_exits_with_code_2`, `src/config.rs::tls_modes_require_their_files` |
| Unreadable certificate rejected | `tidedb-node/tests/process.rs::unreadable_tls_certificate_stops_the_node_before_it_listens`, `src/tls.rs::bad_files_are_named_in_the_error` |
| HTTPS with the cluster CA | `tidedb-node/tests/tls.rs::client_api_over_https_with_the_cluster_ca` |
| Plain HTTP refused on a TLS port | `tidedb-node/tests/tls.rs::plain_http_to_a_tls_port_gets_no_response_and_is_counted` |
| Untrusted server certificate rejected | `tidedb-node/tests/tls.rs::client_that_does_not_trust_the_ca_rejects_the_server` |
| TLS cluster forms and replicates | `tidedb-node/tests/tls.rs::tls_cluster_forms_and_replicates` |
| Node from another CA cannot join | `tidedb-node/tests/tls.rs::node_with_a_certificate_from_another_ca_cannot_join` |
| Peer API refuses a client without a certificate | `tidedb-node/tests/tls.rs::peer_api_refuses_a_client_without_a_certificate` |
| Peer certificate must name the dialled address | `tidedb-node/tests/tls.rs::peer_certificate_must_name_the_dialled_address` |
| Failed handshakes counted | `tidedb-node/tests/tls.rs::plain_http_to_a_tls_port_gets_no_response_and_is_counted` |

### metrics, cli-client, container-image, kubernetes-deployment (TLS additions)

| Scenario | Verification |
|---|---|
| TLS metric exported | `tidedb-node/tests/tls.rs::tls_metrics_are_exported_for_both_apis`, `src/metrics.rs::renders_counters_and_histograms` |
| CLI with a private CA | `tidedb-cli/tests/cli.rs::https_node_with_a_private_ca` |
| Certificates for a cluster | `tidedb-cli/tests/cli.rs::certificates_from_tidedb_certs_form_a_tls_cluster` |
| Healthy with TLS | `scripts/check-image.sh` step 5 (certificates from the image's `tidedb certs`) |
| Chart renders TLS | `scripts/check-chart.sh` |
| Existing Secret used | `scripts/check-chart.sh` |
| TLS cluster on kind | `scripts/k8s-e2e.sh --tls` (since add-authentication run as `--tls --auth` by `scripts/vm-check k8s-secure` and the CI `e2e` job with TLS and authentication) |

### test-vm (additions)

| Scenario | Verification |
|---|---|
| Delete leaves no disk behind | `scripts/vm delete` after a `scripts/vm-check` run, then `limactl disk ls` (with `LIMA_HOME=~/.colima/_lima`) has no `colima-tidedb-test` |
| Held lock costs no build | `scripts/vm-check k8s` with `TIDEDB_TEST_VM_LOCK` pointing at a lock owned by another project exits 1 before the image build |

## Authentication scenarios

These come from the `add-authentication` change. Tests write token files with the hashes of
known test tokens (`tidedb_node::auth::hash_field`); the CLI tests also use `tidedb token create`.

### client-authentication

| Scenario | Test |
|---|---|
| Open without a token file | `tidedb-node/tests/auth.rs::open_without_a_token_file` |
| Invalid token file rejected | `tidedb-node/tests/process.rs::invalid_token_file_stops_the_node_before_it_listens`, `src/auth.rs::bad_lines_are_named_by_number`, `src/auth.rs::load_errors_name_the_file` |
| Token file anyone may change rejected | `tidedb-node/tests/process.rs::token_file_others_may_change_stops_the_node_before_it_listens` (`0666`), `src/auth.rs::a_token_file_others_may_change_is_refused` |
| Token file the group may change rejected | `tidedb-node/tests/process.rs::token_file_others_may_change_stops_the_node_before_it_listens` (`0664`), `src/auth.rs::a_token_file_others_may_change_is_refused` |
| Health stays open | `tidedb-node/tests/auth.rs::health_stays_open` |
| Other methods on the health paths need a token | `tidedb-node/tests/auth.rs::other_methods_on_the_health_paths_need_a_token`, `src/auth.rs::each_route_needs_its_role` |
| Request without a token refused | `tidedb-node/tests/auth.rs::request_without_a_token_is_refused_and_not_written` |
| Unknown token refused | `tidedb-node/tests/auth.rs::unknown_token_is_refused` |
| Authenticated cluster replicates | `tidedb-node/tests/auth.rs::authenticated_cluster_replicates` |
| Roles limit what a token can do | `tidedb-node/tests/auth.rs::roles_limit_what_a_token_can_do`, `src/auth.rs::each_route_needs_its_role` |
| Token revoked without a restart | `tidedb-node/tests/auth.rs::token_revoked_without_a_restart`, `src/auth.rs::reload_uses_valid_changes_and_ignores_broken_ones` |
| Broken token file keeps the previous tokens | `tidedb-node/tests/process.rs::broken_token_file_is_logged_and_the_previous_tokens_keep_working` |
| Warning without TLS | `tidedb-node/tests/process.rs::auth_without_tls_warns_about_what_stays_unprotected` |

### metrics, cli-client, transport-security, kubernetes-deployment (authentication additions)

| Scenario | Verification |
|---|---|
| Authentication metrics exported | `tidedb-node/tests/auth.rs::authentication_metrics_are_exported` |
| CLI with a token | `tidedb-cli/tests/cli.rs::cli_with_a_token` |
| Token file other users can read | `tidedb-cli/tests/cli.rs::token_file_other_users_can_read_warns`, `src/main.rs::token_file_permission_rule` |
| Empty TIDEDB_TOKEN counts as unset | `tidedb-cli/tests/cli.rs::empty_tidedb_token_counts_as_unset` |
| Token for a node | `tidedb-cli/tests/cli.rs::token_for_a_node`, `src/token.rs::tokens_are_random_and_hashed_like_sha256sum` |
| CLI prints metrics | `tidedb-cli/tests/cli.rs::metrics_command_prints_the_exposition` |
| Validity out of range refused | `tidedb-cli/tests/cli.rs::certificate_validity_must_be_between_1_and_36500_days` |
| Key readable by other users refused | `tidedb-node/tests/process.rs::tls_key_other_users_can_read_stops_the_node_before_it_listens`, `src/tls.rs::a_key_other_users_can_read_is_refused` |
| Protected key accepted | `src/tls.rs::key_permission_rule` (root-owned `0440` and `0640`), `src/tls.rs::a_key_other_users_can_read_is_refused` (`0600`, `0400`); on kind the root-owned `0440` key from the Secret volume |
| Chart renders authentication | `scripts/check-chart.sh` |
| Existing token Secret used | `scripts/check-chart.sh` |
| Secure cluster on kind | `scripts/k8s-e2e.sh --tls --auth` (`scripts/vm-check k8s-secure`, CI `e2e` job with TLS and authentication) |

### test-vm (changed: `k8s-secure` replaces `k8s-tls`, then adds the operator; the lock is taken before the build)

| Scenario | Verification |
|---|---|
| Compose check in the VM | `scripts/vm-check all` (its compose part) |
| Kind end-to-end in the VM | `scripts/vm-check all` (its `k8s` part) |
| VM deleted after a failure | `scripts/vm-check k8s-secure` in a throw-away copy with recording `scripts/vm` and `docker` stubs whose `vm ssh` fails |
| Held lock costs no build | `scripts/vm-check k8s` with `TIDEDB_TEST_VM_LOCK` pointing at a lock owned by another project |
| Lock held during the build | `scripts/vm-check k8s` in a throw-away copy with the real `scripts/vm`, a temporary lock and a `docker` stub that tries to take the lock during the build |
| Failed build releases the lock | the same copy, with a build that fails |

## Operator scenarios

These come from the `add-scale-in-operator` change.

### kubernetes-operator

| Scenario | Test |
|---|---|
| Replicas below one refused | `tidedb-operator/src/crd.rs::the_crd_has_subresources_and_validation` (`minimum: 1`); on kind `scripts/k8s-e2e.sh --operator` (`kubectl patch --dry-run=server` with `replicas: 0`) |
| CRD in the chart matches the code | `tidedb-operator/src/crd.rs::crd_in_the_chart_matches_the_code`; `scripts/check-image.sh` (the image's `tidedb-operator crd`) |
| Scale in by one | `tidedb-operator/tests/operator.rs::scale_in_by_one` |
| Scale in by two | `tidedb-operator/tests/operator.rs::scale_in_by_two` |
| Scale out through the resource | `tidedb-operator/tests/operator.rs::scale_out` |
| Down node blocks scale-in | `tidedb-operator/tests/operator.rs::a_down_node_blocks_scale_in`, `src/plan.rs::scale_in_gates` |
| Scale-in cancelled | `tidedb-operator/tests/operator.rs::raising_replicas_cancels_a_scale_in`, `src/plan.rs::raising_replicas_cancels_a_scale_in_that_has_not_started` |
| Failed decommission retried | `tidedb-operator/tests/operator.rs::a_failed_decommission_is_reported_and_retried`, `src/plan.rs::failed_decommission_waits_then_retries` |
| Operator restarted during a decommission | `tidedb-operator/tests/operator.rs::an_operator_restarted_during_a_decommission_finishes_it` |
| Operator with TLS and a rotated token | `tidedb-operator/tests/operator.rs::operator_with_tls_and_a_rotated_token`; on kind `scripts/k8s-e2e.sh --tls --auth --operator` |

### kubernetes-deployment, cluster-membership, container-image (operator additions)

| Scenario | Verification |
|---|---|
| Scale out and back in | `scripts/k8s-e2e.sh` (`scripts/vm-check k8s`) |
| Scale out and back in with the operator | `scripts/k8s-e2e.sh --tls --auth --operator` (`scripts/vm-check k8s-secure`, CI `e2e` job with TLS, authentication and the operator) |
| Chart renders the operator | `scripts/check-chart.sh` |
| Helm upgrade keeps the live replica count | `scripts/k8s-e2e.sh --operator` (`helm get manifest` after the scale-in upgrade) |
| Client disconnects during a decommission | `tidedb-node/tests/topology.rs::a_decommission_finishes_when_its_client_disconnects` |
| Repeated decommission request | `tidedb-node/tests/topology.rs::a_repeated_decommission_request_waits_for_the_running_one` |
| Build from a clean checkout | `scripts/check-image.sh` (step 6: the three binaries, no toolchain) |

## Operator hardening scenarios

These come from the `harden-operator` change.

### kubernetes-operator (changed: claims named by the StatefulSet, writes based on a current read, health)

| Scenario | Test |
|---|---|
| Scale in by one | `tidedb-operator/tests/operator.rs::scale_in_by_one` |
| Scale in by two | `tidedb-operator/tests/operator.rs::scale_in_by_two` |
| Claims named by the StatefulSet's templates | `tidedb-operator/tests/operator.rs::claims_follow_the_statefulset_templates`, `src/k8s.rs::claim_names`, `src/plan.rs::every_claim_of_the_removed_pod_is_deleted` |
| Resource changed during a pass | `tidedb-operator/tests/operator.rs::a_resource_changed_during_a_pass_is_not_acted_on`, `src/k8s.rs::writes_carry_the_resource_version` |
| StatefulSet changed during a pass | `tidedb-operator/tests/operator.rs::a_statefulset_changed_during_a_pass_is_not_overwritten`, `src/k8s.rs::writes_carry_the_resource_version` |
| Stale writes refused on Kubernetes | `scripts/k8s-e2e.sh --operator` (stale status and scale patches, server-side dry run) |
| Readiness follows the last pass | `tidedb-operator/tests/operator.rs::readiness_follows_the_last_pass`, `src/health.rs::ready_follows_the_last_pass` |
| Stuck pass fails liveness | `tidedb-operator/tests/operator.rs::a_stuck_pass_fails_liveness`, `src/health.rs::a_stuck_pass_fails_liveness_until_it_ends` |
| Operator flags match the binary | `tidedb-operator/tests/reference.rs::operator_flags_match_the_docs` |

### kubernetes-deployment, development-environment, ci-pipeline (hardening additions)

| Scenario | Verification |
|---|---|
| Chart renders the operator probes | `scripts/check-chart.sh` |
| Operator ready on kind | `scripts/k8s-e2e.sh --tls --auth --operator` (`scripts/vm-check k8s-secure`) |
| Tools from the pinned image | `scripts/dev sh -c` printing each tool's version |
| Rebuilt when inputs change | `scripts/dev` after a change to `tools/dev/fetch.sh` |
| Licence outside the allow-list refused | `cargo deny check licenses` with a licence removed from `deny.toml` |
| Known vulnerability refused | `scripts/dev --net ./check security` (it failed on `serde_json` 1.0.156 and passes with 1.0.157) |
| Dependency policy step | actionlint (in `./check`) and the CI check job's cargo-deny step |

## Backup scenarios

These come from the `add-backups` change.

### storage-engine (snapshots)

| Scenario | Test |
|---|---|
| Snapshot holds every acknowledged write | `tidedb-storage/src/engine.rs::snapshot_holds_every_acknowledged_write` |
| Snapshot outlives compaction | `tidedb-storage/src/engine.rs::snapshot_outlives_compaction` |
| Snapshot into an existing directory refused | `tidedb-storage/src/engine.rs::snapshot_into_an_existing_directory_is_refused` |
| Merged snapshots keep the newest version | `tidedb-storage/src/engine.rs::merged_snapshots_keep_the_newest_version` |

### backups

| Scenario | Test |
|---|---|
| Node snapshot over the API | `tidedb-node/tests/backups.rs::node_snapshot_over_the_api` |
| Snapshot endpoints need the admin role | `tidedb-node/tests/auth.rs::snapshot_and_load_endpoints_need_the_admin_role` |
| Snapshot names are checked | `tidedb-node/tests/backups.rs::snapshot_names_are_checked` |
| Loaded records keep their timestamps | `tidedb-node/tests/backups.rs::loaded_records_keep_their_timestamps` |
| Load needs the replicas | `tidedb-node/tests/backups.rs::load_needs_the_replicas` |
| Cluster snapshot to a directory | `tidedb-cli/tests/backup.rs::cluster_snapshot_to_a_directory` |
| Cluster snapshot refuses a down node | `tidedb-cli/tests/backup.rs::cluster_snapshot_refuses_a_down_node`, `::unreachable_advertised_address_is_refused` |
| Snapshot refuses crafted names from a node | `tidedb-cli/tests/backup.rs::snapshot_refuses_crafted_names_from_a_node` |
| Signature matches the AWS example | `tidedb-cli/src/s3.rs::signature_matches_the_aws_example` |
| Missing credentials | `tidedb-cli/tests/backup.rs::missing_credentials` |
| Object storage endpoint is checked | `tidedb-cli/src/s3.rs::endpoint_is_scheme_host_and_port_only` |
| Cluster snapshot to object storage | `tidedb-cli/tests/backup.rs::cluster_snapshot_to_object_storage` (an in-process S3 server that verifies every signature); `scripts/check-backup.sh` (VersityGW) |
| Restore into a new cluster | `tidedb-cli/tests/backup.rs::restore_into_a_new_cluster` |
| Damaged backup refused | `tidedb-cli/tests/backup.rs::damaged_backup_is_refused` |
| Crafted backup.json refused | `tidedb-cli/tests/backup.rs::crafted_backup_json_is_refused_in_a_directory`, `::crafted_backup_json_is_refused_from_object_storage`; `tidedb-cli/src/backup.rs::backup_names_are_checked`, `::restore_reads_only_inside_the_backup` |
| SSTable missing from backup.json refused | `tidedb-cli/tests/backup.rs::sstable_missing_from_backup_json_is_refused` |
| Verification finds changed keys | `tidedb-cli/tests/backup.rs::verification_finds_changed_keys` |

### container-image, test-vm (backup additions)

| Scenario | Verification |
|---|---|
| HTTPS client for object storage | `scripts/check-image.sh` (step 7) |
| Backup check in the VM | `scripts/check-backup.sh` (`scripts/vm-check backup`) |

## Paged scan scenarios

These come from the `add-paged-scans` change.

### storage-engine (paged range iteration)

| Scenario | Test |
|---|---|
| Pages cover a range | `tidedb-storage/src/engine.rs::pages_cover_a_range`; `tidedb-storage/tests/model.rs::engine_matches_model` (pages of the whole ring equal one full scan after every random operation) |

### scans

| Scenario | Test |
|---|---|
| Scan visits every key once | `tidedb-node/tests/scan.rs::scan_visits_every_key_once`, `::keys_that_are_not_utf8_are_returned_in_base64` |
| Keys without values | `tidedb-node/tests/scan.rs::scan_visits_every_key_once` (second half) |
| Invalid scan parameters | `tidedb-node/tests/scan.rs::invalid_scan_parameters_are_refused`; `tidedb-node/src/scan.rs::cursor_round_trip_and_refusals` |
| Scan at all returns the newest version | `tidedb-node/tests/scan.rs::scan_at_all_returns_the_newest_version`; `tidedb-node/src/scan.rs::merge_keeps_the_newest_version_of_each_key` |
| Short replica answer hides no key | `tidedb-node/tests/scan.rs::short_replica_answer_hides_no_key`; `tidedb-node/src/scan.rs::merge_stops_at_a_short_answer` |
| Scan with a replica down | `tidedb-node/tests/scan.rs::scan_with_a_replica_down` |
| Resume after a node joins | `tidedb-node/tests/scan.rs::scan_resumes_after_a_node_joins` |

### cli-client, client-authentication, metrics (scan additions)

| Scenario | Test |
|---|---|
| Export every key | `tidedb-cli/tests/cli.rs::scan_exports_every_key`, `::keys_only_prints_binary_keys_in_base64` |
| Resume a failed scan | `tidedb-cli/tests/cli.rs::failed_scan_prints_the_cursor_to_resume_from`, `::scan_failing_after_some_pages_keeps_the_printed_lines` |
| Roles limit what a token can do (now with scans) | `tidedb-node/tests/auth.rs::roles_limit_what_a_token_can_do`; `tidedb-node/src/auth.rs::each_route_needs_its_role` |
| Scan pages are counted | `tidedb-node/tests/metrics.rs::scan_pages_are_counted` |

## Zone scenarios

These come from the `add-zone-aware-replicas` change.

### data-partitioning (zones)

| Scenario | Test |
|---|---|
| Three distinct replicas (unchanged) | `tidedb-node/src/ring.rs::replica_lists_hold_distinct_nodes` |
| Small cluster (unchanged) | `tidedb-node/src/ring.rs::small_cluster_uses_every_node` |
| Adding a node (unchanged) | `tidedb-node/src/ring.rs::adding_a_node_moves_only_keys_it_takes_over` |
| Membership changes with zones | `tidedb-node/src/ring.rs::membership_changes_with_zones_replace_at_most_one_member` |
| Copies in different zones | `tidedb-node/src/ring.rs::copies_land_in_different_zones` |
| Fewer zones than copies | `tidedb-node/src/ring.rs::fewer_zones_than_copies_still_gives_n_nodes` |
| Placement without zones is unchanged | `tidedb-node/src/ring.rs::placement_without_zones_is_unchanged` |
| Losing a zone keeps every key readable | `tidedb-node/tests/zones.rs::losing_a_zone_keeps_every_key_readable` |
| Invalid zone | `tidedb-node/src/config.rs::invalid_values_name_the_setting` |

### cluster-membership, client-api, cli-client (zones)

| Scenario | Test |
|---|---|
| Restart keeps identity (unchanged) | `tidedb-node/src/identity.rs::restart_keeps_identity_and_bumps_generation` |
| Wrong cluster (unchanged) | `tidedb-node/src/identity.rs::wrong_cluster_names_both` |
| Zone change refused | `tidedb-node/src/identity.rs::zone_is_pinned_at_first_start`, `::identity_from_before_zones_has_no_zone` |
| Zones reach every node | `tidedb-node/tests/zones.rs::zones_reach_every_node`; `tidedb-node/src/membership.rs::known_locations_are_kept_and_rebuild_the_ring` |
| Messages stay readable by 0.2 nodes | `tidedb-node/src/protocol.rs::messages_stay_readable_by_0_2_nodes`, `::messages_from_0_2_nodes_read_without_locations`, `::a_location_list_of_the_wrong_length_is_ignored` |
| Adding a zone to a running cluster | `tidedb-node/tests/zones.rs::adding_a_zone_to_a_running_cluster` |
| Inspect a three-node cluster (unchanged) | `tidedb-node/tests/membership.rs::cluster_status_lists_all_members_with_shares_adding_up_to_100` |
| Status shows zones | `tidedb-node/tests/zones.rs::zones_reach_every_node` |
| Status table | `tidedb-cli/tests/cli.rs::cluster_status_shows_one_row_per_node` |
| Status table with zones | `tidedb-cli/tests/cli.rs::cluster_status_shows_zones` |

### storage-engine, scans (review follow-up)

| Scenario | Test |
|---|---|
| Zero limits still make progress | `tidedb-storage/src/engine.rs::zero_limits_still_make_progress` |
| Invalid scan parameters (unchanged; the page size note added) | `tidedb-node/tests/scan.rs::invalid_scan_parameters_are_refused` |

## Remembered member scenarios

These come from the `remember-members-across-restarts` change.

### cluster-membership (members remembered across restarts)

| Scenario | Test |
|---|---|
| Three nodes form a cluster (unchanged) | `tidedb-node/tests/membership.rs::three_nodes_form_a_cluster` |
| Seed temporarily unavailable (unchanged) | `tidedb-node/tests/membership.rs::a_node_waits_for_an_unavailable_seed` |
| Restarted seed keeps its view | `tidedb-node/tests/membership.rs::restarted_seed_keeps_its_view`; `tidedb-node/src/known_members.rs::members_round_trip_with_their_zones`, `::heartbeats_do_not_change_the_fingerprint` |
| Unreadable member file | `tidedb-node/tests/membership.rs::a_damaged_member_file_is_ignored`; `tidedb-node/src/known_members.rs::a_damaged_file_is_named_in_the_error`, `::a_member_listed_twice_or_without_tokens_is_refused` |

## Region scenarios

These come from the `add-regions` change.

### data-partitioning (regions)

| Scenario | Test |
|---|---|
| Three distinct replicas (unchanged) | `tidedb-node/src/ring.rs::replica_lists_hold_distinct_nodes` |
| Small cluster (unchanged) | `tidedb-node/src/ring.rs::small_cluster_uses_every_node` |
| Adding a node (unchanged) | `tidedb-node/src/ring.rs::adding_a_node_moves_only_keys_it_takes_over` |
| Membership changes with zones (unchanged) | `tidedb-node/src/ring.rs::membership_changes_with_zones_replace_at_most_one_member` |
| Membership changes with regions | `tidedb-node/src/ring.rs::membership_changes_with_regions_replace_at_most_one_member` |
| Mismatched replication factor (unchanged) | `tidedb-node/tests/membership.rs::mismatched_replication_factor_is_refused` |
| Mismatched replication list | `tidedb-node/tests/regions.rs::mismatched_replication_lists_are_refused` |
| Copies per region | `tidedb-node/src/ring.rs::copies_per_region` |
| Same number of copies in each region | `tidedb-node/src/ring.rs::same_number_of_copies_in_each_region` |
| Placement without regions is unchanged | `tidedb-node/src/ring.rs::placement_without_regions_is_unchanged` |
| Regions in walk order | `tidedb-node/src/ring.rs::copies_per_region`, `::placement_without_regions_is_unchanged` |
| Invalid region | `tidedb-node/src/config.rs::invalid_values_name_the_setting` |
| Invalid replication factor | `tidedb-node/src/config.rs::invalid_values_name_the_setting`; `tidedb-node/src/ring.rs::replication_settings_parse_and_print`; `tidedb-node/tests/process.rs::invalid_replication_factor_fails_fast` |
| Losing a region keeps every key | `tidedb-node/tests/regions.rs::local_quorum_keeps_working_without_the_other_region` |

### replication (regions)

| Scenario | Test |
|---|---|
| Quorum write with one replica down (unchanged) | `tidedb-node/tests/replication.rs::quorum_write_succeeds_with_one_replica_down` |
| All write with one replica down (unchanged) | `tidedb-node/tests/replication.rs::all_write_fails_with_one_replica_down_and_says_why` |
| One read with two replicas down (unchanged) | `tidedb-node/tests/replication.rs::read_at_one_succeeds_with_two_replicas_down` |
| Local quorum with a region down | `tidedb-node/tests/regions.rs::local_quorum_keeps_working_without_the_other_region` |
| A slow region does not delay local quorum | `tidedb-node/tests/regions.rs::a_slow_region_does_not_delay_local_quorum` |
| Local quorum without local copies | `tidedb-node/src/coordinator.rs::local_quorum_counts_only_the_coordinators_region` |
| Quorum write then quorum read (unchanged) | `tidedb-node/tests/replication.rs::quorum_read_after_quorum_write_sees_it_through_every_node` |
| Local quorum write then local quorum read | `tidedb-node/tests/regions.rs::local_quorum_keeps_working_without_the_other_region` |
| Hints carry writes to a region that was down | `tidedb-node/tests/regions.rs::local_quorum_keeps_working_without_the_other_region` |
| Repair carries writes between regions | `tidedb-node/tests/regions.rs::repair_carries_writes_between_regions` |

### cluster-membership (regions)

| Scenario | Test |
|---|---|
| Restart keeps identity (unchanged) | `tidedb-node/src/identity.rs::restart_keeps_identity_and_bumps_generation` |
| Wrong cluster (unchanged) | `tidedb-node/src/identity.rs::wrong_cluster_names_both` |
| Zone change refused (unchanged) | `tidedb-node/src/identity.rs::zone_is_pinned_at_first_start`, `::identity_from_before_zones_has_no_zone` |
| Region change refused | `tidedb-node/src/identity.rs::region_is_pinned_at_first_start` |
| Zones reach every node (unchanged) | `tidedb-node/tests/zones.rs::zones_reach_every_node` |
| Messages stay readable by 0.2 nodes | `tidedb-node/src/protocol.rs::messages_stay_readable_by_0_2_nodes`, `::messages_from_0_2_nodes_read_without_locations`, `::a_location_list_of_the_wrong_length_is_ignored` |
| Adding a zone to a running cluster (unchanged) | `tidedb-node/tests/zones.rs::adding_a_zone_to_a_running_cluster` |
| Regions reach every node | `tidedb-node/tests/regions.rs::regions_reach_every_node`; `tidedb-node/src/membership.rs::known_locations_are_kept_and_rebuild_the_ring`; `tidedb-node/src/known_members.rs::members_round_trip_with_their_zones` (regions too), `::a_file_from_before_regions_reads_without_regions` |
| Unreadable trailing field | `tidedb-node/src/protocol.rs::an_unreadable_trailing_field_is_not_a_0_2_sender` |
| Warning about 0.2 nodes | `tidedb-node/src/gossip.rs::warning_about_0_2_nodes_needs_locations_and_waits_a_minute` |

### client-api, cli-client, scans, kubernetes-deployment (regions)

| Scenario | Test |
|---|---|
| Successful put (unchanged) | `tidedb-node/tests/api.rs::put_get_delete_round_trip` |
| Inspect a three-node cluster (unchanged) | `tidedb-node/tests/membership.rs::cluster_status_lists_all_members_with_shares_adding_up_to_100` |
| Status shows zones (unchanged) | `tidedb-node/tests/zones.rs::zones_reach_every_node` |
| Status shows regions | `tidedb-node/tests/regions.rs::regions_reach_every_node` |
| Status table (now with a `REGION` column) | `tidedb-cli/tests/cli.rs::cluster_status_shows_one_row_per_node` |
| Status table with zones (unchanged) | `tidedb-cli/tests/cli.rs::cluster_status_shows_zones` |
| Status table with regions | `tidedb-cli/tests/cli.rs::cluster_status_shows_regions` |
| Round trip (unchanged) | `tidedb-cli/tests/cli.rs::put_get_delete_round_trip` |
| Missing key (CLI, unchanged) | `tidedb-cli/tests/cli.rs::missing_key_exits_with_code_2` |
| Local quorum from the CLI | `tidedb-cli/tests/cli.rs::local_quorum_from_the_cli` |
| Scan at all returns the newest version (unchanged) | `tidedb-node/tests/scan.rs::scan_at_all_returns_the_newest_version` |
| Short replica answer hides no key (unchanged) | `tidedb-node/tests/scan.rs::short_replica_answer_hides_no_key` |
| Scan at local quorum with a region down | `tidedb-node/tests/regions.rs::local_quorum_keeps_working_without_the_other_region` |
| Rendered topology settings | `scripts/check-chart.sh` ("zones and regions from node labels") |
| Pods take their node's zone | `scripts/k8s-e2e.sh` step 3 (`scripts/vm-check k8s`, CI) |
