# Tasks

## 1. Storage engine

- [x] 1.1 Make the compaction merge generic over its sources, add `SsTable::iter_from(lo, after)` and `Engine::scan_page(lo, hi, after, limit, max_bytes)`; verify with unit tests (memtable, immutable memtable and SSTables holding versions of the same keys, wrapping and single-token intervals, byte limit) and a model-based property test that pages equal `scan_range`, broken once (the SSTable start block off by one; the start position ignored) to confirm a test fails

## 2. Node

- [x] 2.1 Add the `/internal/v1/scan` peer route, the cursor format and the coordinator's page walk (non-wrapping intervals, consistency level, the cut at a short replica answer, 64 intervals per page); verify with unit tests of the cursor and of the merge, broken once (no cut at a short answer) to confirm a test fails
- [x] 2.2 Add `GET /v1/scan` (parameters, base64 values, `key_base64`, `read` role, metrics); verify with cluster tests: every key once, keys only, invalid parameters, newest version at `all`, short answers, a down replica, a node joining between pages, roles and metrics

## 3. CLI

- [ ] 3.1 Add `tidedb scan` (`--keys-only`, `--limit`, `--cursor`, `--consistency`, the resume hint); verify with CLI tests on in-process clusters

## 4. Documentation

- [ ] 4.1 Update docs/architecture.md, docs/operations.md (exporting every key), docs/testing.md, README, CHANGELOG and AGENTS.md

## Evidence
