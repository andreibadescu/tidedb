# Tasks

## 1. Development container

- [x] 1.1 Add `tools/dev/` (Dockerfile, `fetch.sh` with SHA-256 sums for arm64 and amd64, the Node lock file) and `scripts/dev`; verify the tool versions, the rebuild on an input change and the removal of the old image
- [x] 1.2 Add `scripts/disk-check` and the isolation guards; verify the user, capabilities, read-only `.git`, the refused writable `.git` mount, the refused worktree, the network default and the low-disk stop

## 2. Checks

- [x] 2.1 Add `check` and `flow` from the project-starter template and `quality` with the project's commands; make `scripts/cluster.sh`, `scripts/check-monitoring.sh` and `scripts/check-dep-age.sh` use `CARGO_TARGET_DIR`; fix the shellcheck and hadolint findings; verify `scripts/dev ./check` passes, fails on a formatting error and refuses to run on the host
- [x] 2.2 Verify `scripts/dev --net ./check security` (dependency age and Trivy scans)
- [x] 2.3 Build the production image after the `Dockerfile` lint fix and verify `scripts/check-image.sh` passes
- [x] 2.4 Verify that `./flow` refuses a stale SHA and a change with missing evidence

## 3. Documentation

- [x] 3.1 Point README.md, AGENTS.md, CONTRIBUTING.md and the docs at `scripts/dev`, `./check` and `./flow`; delete the old `target/` directory on the workstation; verify no doc tells contributors to run cargo on the workstation

## Review repairs

- [x] R1 Mount the preferences file only when it is an absolute path to a regular, non-symlink file named `PREFERENCES.md` and refuse any other configured path; specify that one read-only exception; also refuse a root caller on Linux, hash every file in `tools/dev/` and report images that cannot be removed

## Evidence

- PASS | Tools from the pinned image | `scripts/dev sh -c` printing each tool's version | rustc 1.100.0 with rustfmt 1.11.0 and clippy 0.1.100, Helm v4.3.2, actionlint 1.7.12, hadolint 2.16.1, shellcheck 0.10.0, Trivy 0.77.0, rtk 1.3.0, Python 3.13.5, OpenSpec 2.3.0
- PASS | Rebuilt when inputs change | added `tools/dev/probe.txt`, ran `scripts/dev true`, deleted the file and ran it again (after R1; before R1 the same was shown by editing `tools/dev/Dockerfile`) | built `tidedb-dev:452645d3fbb0` and only it remained; after the deletion `tidedb-dev:d3b85569f4b5` was rebuilt and `452645d3fbb0` removed
- PASS | Unprivileged user | `scripts/dev sh -c 'id -u; grep -E "^(CapPrm|CapEff|NoNewPrivs)" /proc/self/status'` | uid 1000, CapPrm and CapEff 0000000000000000, NoNewPrivs 1
- PASS | Preferences mounted read-only | `scripts/dev sh -c` listing `/run/project-starter/`, checking its mount and appending to the file | `PREFERENCES.md` listed and readable, the mount is `ro`, the append failed with "Read-only file system"
- PASS | Unsafe preferences path refused | a throw-away repository with `scripts/dev`, `starter.preferencesFile` set in turn to a symbolic link named `PREFERENCES.md`, `/etc/hosts`, `PREFERENCES.md`, a directory named `PREFERENCES.md` and a path containing a comma | each exited 1 before Docker with "Refusing starter.preferencesFile <path>: ..." naming the rule
- PASS | Root caller refused | `scripts/dev echo` with `uname` and `id` stubs reporting Linux and UID 0 | exit 1, "Refusing to run the container as root. Run scripts/dev as a regular user.", nothing built or started
- PASS | Git metadata is read-only | `scripts/dev touch .git/probe` | "Read-only file system", exit 1
- PASS | Writable Git mount refused | `docker run` of the image with the `scripts/dev` entry guard and the checkout mounted without a read-only `.git` mount | "Refusing to run without a read-only .git mount.", exit 1, the command did not run
- PASS | Worktree refused | a copy of `scripts/dev` in a directory whose `.git` is a `gitdir:` file | "Expected a checkout with its own .git directory. Use a VM-local clone for worktrees.", exit 1, no container started
- PASS | No network by default | `scripts/dev curl https://static.crates.io/`, then `scripts/dev --net cargo fetch --locked` | curl exit 6 (could not resolve host); fetch exit 0
- PASS | Low disk stops the build | `scripts/disk-check 100000` and `scripts/disk-check 10` | "Only 10 GB free; at least 100000 GB are needed", exit 1; the 10 GB check exited 0
- PASS | Clean checkout passes | `scripts/dev ./check` on clean fe5dc7f | exit 0 after fmt, clippy, shellcheck, hadolint, helm lint, actionlint, 15 valid specs and changes, the build, all tests and the monitoring check (about 20 s)
- PASS | A failing check fails the command | appended `fn  probe( ) {}` to `crates/tidedb-types/src/lib.rs`, ran `scripts/dev ./check style`, restored the file | exit 1, the cargo fmt diff names `lib.rs:18`
- PASS | Security checks | `scripts/dev --net ./check security` on clean fe5dc7f | exit 0: 190 crates published before 2026-12-07; Trivy secret scan clean, 0 vulnerabilities in Cargo.lock and the Node lock file, 0 misconfigurations in both Dockerfiles and the chart templates
- PASS | Refused on the host | `scripts/dev sh -c 'env -u STARTER_WORKSPACE ./check'` | exit 2, "Run inside the configured dev container or VM. Missing STARTER_WORKSPACE=1."
- PASS | Stale review refused | `./flow add-dev-container ready 0000000000000000000000000000000000000000` | exit 1, "Review is stale. Review 868ef2ee02ea44911043d3de5adc4001cecc40b2."
- PASS | Missing evidence refused | `./flow add-dev-container ready <HEAD>` before this evidence was recorded | exit 1, "Missing PASS evidence for Security checks" and every other scenario
- PASS | Documented commands | searched README, AGENTS.md, CONTRIBUTING.md, SECURITY.md and docs for cargo commands, then ran the README quick start through `scripts/dev` | cargo appears only in CI job descriptions and inside blocks introduced as a `scripts/dev` shell; the quick start built, 3 members were up, the put was acknowledged by 2 replicas and node 3 returned the value
- PASS | R1 | the three scenarios above plus `shellcheck scripts/dev` and `scripts/dev ./check` | unsafe preferences paths and a root caller are refused, the real preferences file is mounted read-only, a new file in `tools/dev/` changes the image tag, superseded images are removed with failures reported; shellcheck clean, `./check` exit 0
