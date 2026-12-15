# test-vm Specification

## Purpose

Lets contributors run the multi-node compose check and the kind end-to-end test locally, in a
disposable VM that shares nothing with the workstation and respects the machine-wide test-VM
lock and size limits.

## Requirements

### Requirement: The test VM holds the shared lock
`scripts/vm up` SHALL take the test-VM lock (`~/p/stack/.locks/test-vm`, owner `tidedb <UTC time>`)
before creating the `tidedb-test` VM, and SHALL refuse without creating anything when another
project holds it. `scripts/vm delete` SHALL delete the VM together with its data disk, and remove
the lock only when TideDB owns it. The VM SHALL have at most 4 CPUs, 6 GiB of memory and a 15 GiB
disk.

#### Scenario: VM created under the lock
- **WHEN** a contributor runs `scripts/vm up` while no project holds the lock
- **THEN** the lock's owner file names `tidedb`, and the `tidedb-test` VM runs with 4 CPUs, 6 GiB and a 15 GiB disk

#### Scenario: Lock held by another project
- **WHEN** `scripts/vm up` runs while the lock's owner is another project
- **THEN** it exits 1, names the owner, and neither creates a VM nor changes the lock

#### Scenario: Delete releases only TideDB's lock
- **WHEN** `scripts/vm delete` runs
- **THEN** the VM is deleted and the lock removed if TideDB owns it, while a lock owned by another project is left in place

#### Scenario: Delete leaves no disk behind
- **WHEN** `scripts/vm delete` has deleted the VM
- **THEN** no `colima-tidedb-test` disk is left in Colima's disk list

### Requirement: The test VM shares nothing with the workstation
The VM SHALL have no folders shared from the workstation, no port forwarding and no SSH config
entry, and SHALL never become the active Docker context. `scripts/vm` SHALL refuse to use a VM
that has a shared folder. Files SHALL go in as a tar of the checkout's tracked files, and images
as an archive whose SHA-256 is checked on both sides before it is loaded. kind, kubectl and Helm
SHALL be installed in the VM only after their SHA-256 matches.

#### Scenario: No shares
- **WHEN** `scripts/vm up` has created the VM
- **THEN** the VM has no virtiofs, 9p or sshfs mounts and no `/Users`, and the Mac's active Docker context is unchanged

#### Scenario: Image checked on both sides
- **WHEN** `scripts/vm load tidedb:e2e` runs
- **THEN** the archive's SHA-256 computed on the Mac matches the one computed in the VM, and the image is loaded only then

#### Scenario: Only tracked files go in
- **WHEN** `scripts/vm sync` runs with an ignored file in the checkout
- **THEN** `~/tidedb` in the VM has the tracked files and not the ignored one

#### Scenario: Tools pinned by checksum
- **WHEN** `scripts/vm up` provisions the VM
- **THEN** kind v0.33.0, kubectl v1.37.0 and Helm v4.3.2 are installed after their SHA-256 checks

### Requirement: Compose and kind checks run in the test VM
`scripts/vm-check compose | k8s | k8s-secure | all [--keep]` SHALL take the test-VM lock
(`scripts/vm lock`) before building the image in the default Colima VM, then create the test VM,
load the image and files, run `scripts/check-compose.sh` and/or `scripts/k8s-e2e.sh`
(`--tls --auth --operator` for `k8s-secure`) in it, and delete the VM and release the lock
whatever the outcome, unless `--keep` left a VM. Its exit code SHALL be the checks' exit code.

#### Scenario: Compose check in the VM
- **WHEN** a contributor runs `scripts/vm-check compose`
- **THEN** the three nodes, Prometheus and Grafana come up from the prebuilt image, the failure demo passes, `TideDBNodeDown` fires, and the command exits 0

#### Scenario: Kind end-to-end in the VM
- **WHEN** a contributor runs `scripts/vm-check k8s`
- **THEN** every step of `scripts/k8s-e2e.sh` passes on a kind cluster from the pinned node image and the command exits 0

#### Scenario: VM deleted after a failure
- **WHEN** a check inside the VM fails
- **THEN** `scripts/vm-check` exits non-zero, and the VM is deleted and the lock released

#### Scenario: Held lock costs no build
- **WHEN** `scripts/vm-check k8s` runs while another project holds the test-VM lock
- **THEN** it exits 1 naming the owner before building the image

#### Scenario: Lock held during the build
- **WHEN** another project tries to take the test-VM lock while `scripts/vm-check` builds the image
- **THEN** its `mkdir` of the lock fails, because the lock's owner file already names `tidedb`

#### Scenario: Failed build releases the lock
- **WHEN** the image build fails in `scripts/vm-check`
- **THEN** it exits non-zero without creating the VM, and the lock is released

### Requirement: Backup check runs in the test VM
`scripts/vm-check backup` (and `all`, after the other checks) SHALL run `scripts/check-backup.sh` in
the test VM, with the same lock, image loading and deletion of the VM as the other checks. The
check SHALL back up a cluster from the image to an S3-compatible server that verifies request
signatures and restore it into a new cluster of another size.

#### Scenario: Backup check in the VM
- **WHEN** a contributor runs `scripts/vm-check backup`
- **THEN** a three-node cluster from the image is backed up by a CLI container to an S3-compatible server that checks signatures, restored into a new four-node cluster with every key verified, the VM is deleted, the lock released, and the command exits 0
