## 1. Placement

- [ ] 1.1 Add `Replication` (a number or a list of regions with counts; parsing, validation, canonical text) and place each region's copies with the zone walk among its members (`Ring::with_locations`); verify with unit tests (copies per region, same number in each region, unlisted regions, unchanged placement without regions) and a property test of membership changes with regions, broken once (a region's walk not limited to its members) to confirm a test fails

## 2. Node

- [ ] 2.1 Add `--region` and the list form of `--replication-factor` with validation, pin the region in the identity, carry regions with zones and the replication setting in the join request, keep known locations on merge, compare the setting on join; verify with unit tests (config, identity, both-direction decoding against copies of the 0.2 types, merge) and cluster tests (regions reach every node, mismatched lists)
- [ ] 2.2 Make `Trailing` tell a missing field (0.2 sender) from a damaged one (logged at debug), and warn at most once a minute about 0.2 senders when zones or regions are in use; verify with unit tests, broken once (every error treated as a missing field) to confirm a test fails
- [ ] 2.3 Add `local_quorum` (counting only the coordinator's region in writes, reads, scans and loads; reads and scans ask only local replicas); verify with unit tests of the voters and cluster tests (a region down, an unreachable region, read your writes in a region, hints and repair across regions, scans), broken once (local_quorum counting every replica) to confirm a test fails
- [ ] 2.4 Show `region` and `replication` in `GET /v1/cluster` and a `REGION` column in `tidedb cluster status`; accept `local_quorum` in the CLI; verify with cluster and CLI tests

## 3. Chart

- [ ] 3.1 Add `topology.fromNodeLabels` (zone and region from pod labels through the downward API, spread across zones); verify with the chart render checks and the kind end-to-end test with a labelled node

## 4. Documentation

- [ ] 4.1 Update docs/architecture.md, docs/operations.md (regions, consistency levels across regions, adding a region), docs/deployment.md, docs/testing.md, README (features, roadmap), CHANGELOG and AGENTS.md

## Evidence
