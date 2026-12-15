# Tasks

## 1. Test VM

- [ ] 1.1 Add `scripts/vm` (lock, create with the size limits, isolation check, provisioning with SHA-256 checks, `sync`, `load`, `down`, `delete`, `ssh`); verify the lock, the refused foreign lock, the release rules, no shares, the image checksum on both sides, the tracked-files sync and the tool checksums

## 2. Checks in the VM

- [ ] 2.1 Make `scripts/check-compose.sh` use the CLI in the node containers and a prebuilt `TIDEDB_IMAGE` without building, and pin the kind node image in `scripts/k8s-e2e.sh`
- [ ] 2.2 Add `scripts/vm-check`; verify `compose` and `k8s` pass in the VM and that a failing check still deletes the VM and releases the lock

## 3. Documentation

- [ ] 3.1 Point README.md, AGENTS.md, CONTRIBUTING.md, `docs/deployment.md` and `docs/testing.md` at `scripts/vm-check`, and update the OpenSpec context in `openspec/config.yaml`

## Evidence
