# Tasks

## 1. Test VM

- [x] 1.1 Add `scripts/vm` (lock, create with the size limits, isolation check, provisioning with SHA-256 checks, `sync`, `load`, `down`, `delete`, `ssh`); verify the lock, the refused foreign lock, the release rules, no shares, the image checksum on both sides, the tracked-files sync and the tool checksums

## 2. Checks in the VM

- [x] 2.1 Make `scripts/check-compose.sh` use the CLI in the node containers and a prebuilt `TIDEDB_IMAGE` without building, and pin the kind node image in `scripts/k8s-e2e.sh`
- [x] 2.2 Add `scripts/vm-check`; verify `compose` and `k8s` pass in the VM and that a failing check still deletes the VM and releases the lock

## 3. Documentation

- [x] 3.1 Point README.md, AGENTS.md, CONTRIBUTING.md, `docs/deployment.md` and `docs/testing.md` at `scripts/vm-check`, and update the OpenSpec context in `openspec/config.yaml`

## Evidence

- PASS | VM created under the lock | `scripts/vm up` with a temporary lock path and a recording `colima` stub; the real `scripts/vm-check all --keep` run, then `colima list` | stub: lock owner `tidedb 2026-12-15T11:23:23Z`, `colima start -p tidedb-test --cpu 4 --memory 6 --disk 15 --mount none --activate=false --ssh-config=false --port-forwarder none --runtime docker`; real: lock owner `tidedb 2026-12-15T11:08:19Z` (taken in the same format while waiting for another project's lock, then reused by `up`), `tidedb-test` running with 4 CPUs, 6 GiB, 15 GiB
- PASS | Lock held by another project | `scripts/vm up` while plexus held the real lock | exit 1, "The test-VM lock is held by: plexus 2026-12-15T10:53:59Z. Retry when it is released.", lock owner unchanged, no `tidedb-test` VM
- PASS | Delete releases only TideDB's lock | `scripts/vm delete` after the real run; again while plexus held the real lock; with a temporary lock owned by `lumen` | VM deleted and `~/p/stack/.locks` empty; with plexus's lock and the lumen lock: "the test-VM lock belongs to ... and was left in place", owner files unchanged
- PASS | No shares | inside the kept VM: `findmnt -t virtiofs,9p,fuse.sshfs,sshfs`, `/Users`; on the Mac: `docker context show` | 0 shared mounts, no `/Users`, active context still `colima`
- PASS | Image checked on both sides | `scripts/vm load tidedb:e2e` during `scripts/vm-check all` | sha256 c6b8efa37787645bbccc7da992ab101b659bc9c7ef077bbf5ab098a4a7b59b18 on the workstation and in the test VM, then loaded
- PASS | Only tracked files go in | created the ignored `.cluster/ignored-probe`, ran `scripts/vm sync` (in `vm-check`), listed `~/tidedb` in the VM | 184 tracked files synced, `~/tidedb/.cluster` absent
- PASS | Tools pinned by checksum | provisioning during `scripts/vm up` (each download passes `sha256sum -c` before `install`) | "kind v0.33.0, kubectl v1.37.0, helm v4.3.2+g8346aaa"
- PASS | Compose check in the VM | `scripts/vm-check all --keep` | 3 TideDB nodes up from `tidedb:e2e` without building; Prometheus 3 targets up, 7 rules; Grafana dashboard with 27 panels; quorum write with tidedb-2 stopped; `TideDBNodeDown` firing; tidedb-2 back and the value readable at `all`
- PASS | Kind end-to-end in the VM | the same run, `scripts/k8s-e2e.sh --skip-build` on `kindest/node:v1.37.0` pinned by digest | PASSED after 149 s: 300 writes acknowledged and 0 failed while a pod was deleted, 24 hints delivered, 10906 writes acknowledged during the rolling restart and 0 missing, scaled to 4 and back to 3 with decommission, 9 up members in metrics; the whole run took 303 s
- PASS | VM deleted after a failure | `scripts/vm-check compose` in a throw-away copy with recording `scripts/vm` and `docker` stubs whose `vm ssh` fails (a second real VM run was skipped because the Mac had under 10 GB free) | exit 1; calls in order: build, `vm up`, `vm load`, `vm sync`, `vm ssh` (failed), `vm delete`, `docker rmi tidedb:e2e`; the real `scripts/vm delete` path was exercised after the passing run
