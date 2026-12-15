## MODIFIED Requirements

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
