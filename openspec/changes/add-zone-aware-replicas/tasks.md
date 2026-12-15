# Tasks

## 1. Placement

- [ ] 1.1 Give the ring each member's zone and place replicas with the zone-aware walk (`Ring::with_zones`, `Ring::new` without zones); verify with unit tests (copies in different zones, fewer zones than copies, unchanged placement without zones) and a property test of membership changes with zones, broken once (the second pass skipped; zones ignored in the first pass) to confirm a test fails

## 2. Node

- [ ] 2.1 Add `--zone` with validation, pin it in the identity, carry zones in the gossip and join messages after the 0.2 fields (`Trailing<T>`), keep known zones on merge and rebuild the ring when zones change; verify with unit tests (config, identity, both-direction decoding against copies of the 0.2 types, merge), broken once (a newer state without a zone erases the known one) to confirm a test fails
- [ ] 2.2 Show each member's zone in `GET /v1/cluster` and in `tidedb cluster status`; verify with cluster tests (zones reach every node, losing a zone keeps every key readable, adding a zone to a running cluster) and CLI tests

## 3. Scan pages

- [ ] 3.1 Treat a byte limit of 0 as 1 in `Engine::scan_page`; verify with a unit test (zero limits with a newer memtable version), broken once (the clamp removed) to confirm it fails

## 4. Documentation

- [ ] 4.1 Update docs/architecture.md, docs/operations.md (zones, adding zones to a running cluster, upgrade order, the page size note), docs/testing.md, README (features, roadmap), CHANGELOG and AGENTS.md

## Evidence
