# Design: the test VM

## Context

The default Colima VM runs every project's development containers and must not host clusters.
The shared rules in `~/p/stack/AGENTS.md` require any other VM or cluster to hold the test-VM
lock (`mkdir ~/p/stack/.locks/test-vm`, with an `owner` file) while it exists, and to stay at
4 CPUs / 6 GiB or less. The owner's preferences ask for a separate, share-free, disposable VM
for kind and other privileged tests. plexus does the same with `scripts/vm`; this change follows
its shape.

## Decisions

### Lifecycle and the lock

`scripts/vm up` first checks that the Mac has 10 GB free (`scripts/disk-check`), then creates
the lock directory atomically with `mkdir`. If it already exists and its `owner` file does not
start with `tidedb `, another project holds it: `up` prints the owner and exits 1 without
creating anything. If TideDB already owns it (an earlier `--keep`), `up` reuses the VM. The VM
is created with:

```sh
colima start -p tidedb-test --cpu 4 --memory 6 --disk 15 --mount none \
  --activate=false --ssh-config=false --port-forwarder none --runtime docker
```

`scripts/vm delete` deletes the VM, then removes the lock only if its owner starts with
`tidedb `; `down` stops the VM but keeps the lock, because the VM still exists.
`scripts/vm-check` always ends with `delete` (an `EXIT` trap), unless `--keep` is given.

A 15 GiB sparse disk is enough for the kind node image, Prometheus, Grafana and two TideDB
images; the Mac's disk is shared and was nearly full during this work.

### Isolation

Before every use `scripts/vm` checks inside the VM that there are no virtiofs, 9p or sshfs
mounts and no `/Users`, and that the Mac's active Docker context is not the test VM's. Nothing
from the Mac is mounted: files and images are streamed over `colima ssh` stdin.

- **Files:** `scripts/vm sync` sends a tar of the checkout's tracked files (`git ls-files`, so
  ignored files such as `.cluster/` and secrets never go in) to `~/tidedb` in the VM, replacing
  the previous copy.
- **Images:** `scripts/vm load IMAGE` saves the image from the default VM to a temporary archive,
  computes its SHA-256 on the Mac, streams it in, checks the SHA-256 again in the VM and only
  then runs `docker load`. The archive is deleted on both sides.
- **Tools:** kind v0.33.0, kubectl v1.37.0 and Helm v4.3.2 (the CI versions) are downloaded in
  the VM and installed only when their SHA-256 matches; an installed tool whose checksum still
  matches is kept. Ubuntu in the Colima VM already has Docker with Compose, curl and Python 3.

### The checks

`scripts/vm-check compose | k8s | all [--keep]`:

1. builds `tidedb:e2e` with `docker buildx build --load` in the default VM (the release build
   uses the Dockerfile's `CARGO_BUILD_JOBS=2`),
2. `scripts/vm up`, `scripts/vm load tidedb:e2e`, `scripts/vm sync`,
3. runs `TIDEDB_IMAGE=tidedb:e2e scripts/check-compose.sh` and/or `scripts/k8s-e2e.sh --skip-build`
   in `~/tidedb` inside the VM,
4. deletes the VM and releases the lock, and removes `tidedb:e2e` from the default VM.

`scripts/check-compose.sh` no longer needs a CLI on the machine that runs it: it calls `tidedb`
inside the node containers with `docker compose exec`. With `TIDEDB_IMAGE` set it starts the
stack with `--no-build`, so nothing compiles in the test VM. `scripts/k8s-e2e.sh` creates its
cluster from `kindest/node:v1.37.0` pinned by digest (`KIND_NODE_IMAGE`, the CI value).

## Risks

- **Disk.** The VM grows to a few GB while it runs. `up` refuses below 10 GB free and
  `vm-check` deletes the VM at the end.
- **A crashed run leaves the VM and the lock.** `scripts/vm delete` cleans both up; the lock's
  owner file says which project and when.
- **Lock contention.** When another project holds the lock, `up` fails fast and the work waits;
  no other project's lock is ever removed.
