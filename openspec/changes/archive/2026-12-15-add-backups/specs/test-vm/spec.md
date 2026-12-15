## ADDED Requirements

### Requirement: Backup check runs in the test VM
`scripts/vm-check backup` (and `all`, after the other checks) SHALL run `scripts/check-backup.sh` in
the test VM, with the same lock, image loading and deletion of the VM as the other checks. The
check SHALL back up a cluster from the image to an S3-compatible server that verifies request
signatures and restore it into a new cluster of another size.

#### Scenario: Backup check in the VM
- **WHEN** a contributor runs `scripts/vm-check backup`
- **THEN** a three-node cluster from the image is backed up by a CLI container to an S3-compatible server that checks signatures, restored into a new four-node cluster with every key verified, the VM is deleted, the lock released, and the command exits 0
