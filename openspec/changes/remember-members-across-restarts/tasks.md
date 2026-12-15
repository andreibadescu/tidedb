## 1. Members file

- [ ] 1.1 Write `members.json` when the list of known members changes and merge it into the view before joining; verify with a cluster test (a restarted seed that nobody contacts has its three-node ring and writes at `quorum` to the real replicas), broken once (the file not loaded) to confirm it fails, and a test with a damaged file

## 2. Documentation

- [ ] 2.1 Update docs/operations.md (data directory), docs/architecture.md (membership), docs/testing.md and the CHANGELOG

## Evidence
