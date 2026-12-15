# Tasks

## 1. Development container

- [ ] 1.1 Add `tools/dev/` (Dockerfile, `fetch.sh` with SHA-256 sums for arm64 and amd64, the Node lock file) and `scripts/dev`; verify the tool versions, the rebuild on an input change and the removal of the old image
- [ ] 1.2 Add `scripts/disk-check` and the isolation guards; verify the user, capabilities, read-only `.git`, the refused writable `.git` mount, the refused worktree, the network default and the low-disk stop

## 2. Checks

- [ ] 2.1 Add `check` and `flow` from the project-starter template and `quality` with the project's commands; make `scripts/cluster.sh`, `scripts/check-monitoring.sh` and `scripts/check-dep-age.sh` use `CARGO_TARGET_DIR`; fix the shellcheck and hadolint findings; verify `scripts/dev ./check` passes, fails on a formatting error and refuses to run on the host
- [ ] 2.2 Verify `scripts/dev --net ./check security` (dependency age and Trivy scans)
- [ ] 2.3 Build the production image after the `Dockerfile` lint fix and verify `scripts/check-image.sh` passes
- [ ] 2.4 Verify that `./flow` refuses a stale SHA and a change with missing evidence

## 3. Documentation

- [ ] 3.1 Point README.md, AGENTS.md, CONTRIBUTING.md and the docs at `scripts/dev`, `./check` and `./flow`; delete the old `target/` directory on the workstation; verify no doc tells contributors to run cargo on the workstation

## Evidence
