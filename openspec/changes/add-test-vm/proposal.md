# Proposal: a disposable test VM for the compose stack and kind

## Why

The compose stack check (`scripts/check-compose.sh`) and the Helm chart's end-to-end test on kind
(`scripts/k8s-e2e.sh`) need several TideDB nodes, Prometheus, Grafana and privileged kind node
containers. Since the previous change they run only in CI: on the workstation they would need
kind, kubectl and Helm installed on the Mac, and the compose check even used a CLI built on it.
The machine rules put such workloads in a separate, share-free VM that holds the shared
test-VM lock while it exists, at most 4 CPUs and 6 GiB. Without that VM, a change to the chart
or the compose stack (TLS is next) cannot be verified before it is committed.

## What changes

- `scripts/vm up | down | delete | ssh | sync | load IMAGE` manages a Colima VM, `tidedb-test`
  (4 CPUs, 6 GiB, 15 GiB disk), with no folders shared from the Mac, no port forwarding, no SSH
  config and never the active Docker context. `up` takes the test-VM lock in `~/p/stack/.locks`
  first and refuses when another project holds it; `delete` deletes the VM and releases the
  lock only if TideDB owns it. kind, kubectl and Helm are installed in the VM, each checked
  against a SHA-256 sum. Files go in as a tar of the checkout's tracked files and images as a
  `docker save` archive whose SHA-256 is checked on both sides.
- `scripts/vm-check compose | k8s | all [--keep]` builds the image in the default Colima VM,
  creates the test VM, loads the image and the files, runs the checks inside it, and deletes the
  VM and releases the lock when it finishes, whether the checks pass or fail.
- `scripts/check-compose.sh` uses the CLI inside the node containers instead of one built on the
  workstation, and can use a prebuilt image (`TIDEDB_IMAGE`) without building. `scripts/k8s-e2e.sh`
  creates its kind cluster from the same digest-pinned node image as CI.
- README, AGENTS.md, CONTRIBUTING.md and the docs run these checks through `scripts/vm-check`.

## Who benefits

Contributors can verify chart and compose changes locally, before committing, without installing
anything on the Mac; other projects on the machine keep their share of CPU, memory and disk.

## Out of scope

- CI keeps creating its own kind cluster on GitHub's runners.
- Keeping a VM between runs: every run starts from a fresh VM (`--keep` keeps it for debugging,
  still under the lock).
