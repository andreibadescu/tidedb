## MODIFIED Requirements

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

### Requirement: Compose and kind checks run in the test VM
`scripts/vm-check compose | k8s | k8s-tls | all [--keep]` SHALL check that no other project holds
the test-VM lock, build the image in the default Colima VM, create the test VM, load the image
and files, run `scripts/check-compose.sh` and/or `scripts/k8s-e2e.sh` (with `--tls` for
`k8s-tls`) inside it, and then delete the VM and release the lock whether the checks pass or
fail, unless `--keep` is given. Its exit code SHALL be the checks' exit code.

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
