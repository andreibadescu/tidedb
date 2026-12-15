# Design: development container, ./check and ./flow

## Context

TideDB was built on the workstation: Rust from `rustup`, Helm and kind from a package manager,
and `target/` in the checkout. The owner's preferences forbid developing or installing tools on
the macOS host, and the sibling projects in `~/p/stack` (plexus, lumen) already run everything
through `scripts/dev`, `./check` and `./flow`. This change gives TideDB the same layout, so one
set of habits works across the projects.

## Decisions

### One pinned image, rebuilt only when its inputs change

`tools/dev/Dockerfile` starts from `rust:1.100.0-slim-trixie`, pinned by the digest of its
multi-architecture index (the same base as the production build stage), so the toolchain matches
`rust-toolchain.toml` and rustup never downloads at run time. Debian packages come from a dated
snapshot. Single-binary tools are downloaded in a separate stage and checked against SHA-256
sums for both arm64 and amd64 (`tools/dev/fetch.sh`); Node packages come from a lock file with
integrity hashes. Every tool release was at least 7 days old when pinned; Tokrim is left out
because its oldest release was 5 days old on 2026-12-15.

`scripts/dev` tags the image with a hash of the names and contents of every file in `tools/dev/`
(the build context) and builds it only when that tag is missing; it then removes older images with the `change=tidedb/dev` label, because each is
about 2.5 GB and the Mac's disk is shared.

### Isolation

| Concern | Choice |
|---|---|
| Privileges | user `dev` (UID 1000) on macOS, the calling user on Linux (root is refused), `--cap-drop ALL`, `no-new-privileges` |
| Writable paths | only the checkout; cargo's registry, `target/` and tool caches live in named volumes (`tidedb-cargo-registry`, `tidedb-target`, `tidedb-cache`) |
| Git | `.git` is mounted read-only and the entry command refuses to start without that mount; a worktree whose `.git` is a file is refused, because its real metadata would be outside the mount |
| Network | `--network none` (loopback still works, which is all the in-process cluster tests need) and `CARGO_NET_OFFLINE=true`; `--net` switches both for downloads |
| Shared VM | `--cpus 2`, `CARGO_BUILD_JOBS=2`, `--memory 4g`, `--pids-limit 4096` |
| Preferences | the one path outside the checkout: the owner's preferences file (`starter.preferencesFile`), mounted read-only at `/run/project-starter/PREFERENCES.md` when it exists. The path must be absolute, name a regular file called `PREFERENCES.md` that is not a symbolic link, and contain no comma (the `--mount` separator); anything else is refused, so a changed Git config cannot expose a key or token inside the container |
| Disk | `scripts/disk-check 10` stops before a build when the Mac has less than 10 GB free |

Commits are still made and signed on the Mac: the container cannot write `.git` and never sees
the signing key.

### Checks

`./check` and `./flow` are copied unchanged from the project-starter template (plexus uses the
same files), and the project-specific commands live in `quality`:

- `style`: `cargo fmt --check`, clippy with `-D warnings`, shellcheck, hadolint, `helm lint
  --strict`, actionlint.
- `fast` (default): `style`, plus `openspec validate --all --strict`, the build, all tests and
  `scripts/check-monitoring.sh` against the debug server binary (no second release build).
- `security`: `fast`, plus `scripts/check-dep-age.sh` with the cutoff at the day `Cargo.lock`
  last changed (today when it has uncommitted changes) and Trivy's secret, vulnerability and
  misconfiguration scans of the files Git would publish. It needs `--net`.

`./check` refuses to run outside the container (`STARTER_WORKSPACE=1` is only set there).

### Paths

Cargo builds into `/home/dev/target` in the container (`CARGO_TARGET_DIR`), so a checkout's
`target/` never mixes macOS and Linux binaries. `scripts/cluster.sh`, `scripts/check-monitoring.sh`
and `scripts/check-dep-age.sh` use `CARGO_TARGET_DIR` when set and `target/` otherwise (CI).
The old `target/` directory on the workstation is deleted.

## Risks

- **Timing-sensitive cluster tests on 2 CPUs.** The tests wait with deadlines instead of
  sleeps; the whole suite passed in the container in about 20 s.
- **The test suite and lints now need Docker.** That is the point; the only workstation tools
  are Git and a Docker engine (Colima on macOS).
- **Recovery.** Everything the container keeps is a cache: deleting the three volumes or the
  image only costs a rebuild and a `scripts/dev --net cargo fetch --locked`.
