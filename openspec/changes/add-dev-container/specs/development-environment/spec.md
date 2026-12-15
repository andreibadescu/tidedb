## ADDED Requirements

### Requirement: Development commands run in a pinned container
`scripts/dev [--net] [COMMAND...]` SHALL run the command, or a shell when none is given, in a
container built from `tools/dev/`. The base image SHALL be pinned by its multi-architecture index
digest, every downloaded tool SHALL be checked against a SHA-256 sum for arm64 and amd64, and the
image SHALL be rebuilt only when one of its input files changes, removing the superseded image.

#### Scenario: Tools from the pinned image
- **WHEN** a contributor runs `scripts/dev` with a command that prints the tool versions
- **THEN** it reports Rust 1.100.0 with rustfmt and clippy, Helm 4.3.2, actionlint, hadolint, shellcheck, Trivy, RTK, Python and the OpenSpec CLI, all from the image

#### Scenario: Rebuilt when inputs change
- **WHEN** a file under `tools/dev/` changes and `scripts/dev` runs
- **THEN** a new image tagged with the hash of the inputs is built and the previous `tidedb-dev` image is removed

### Requirement: The container is unprivileged and isolated
The container SHALL run as a non-root user with every Linux capability dropped and
`no-new-privileges`, mount only the checkout writable and its `.git` directory read-only, and
have no network unless `--net` is given. It SHALL refuse to run when `.git` is not a directory
or is not mounted read-only.

#### Scenario: Unprivileged user
- **WHEN** a command in the container prints its user and capabilities
- **THEN** it runs as UID 1000 with an empty effective capability set and `NoNewPrivs` set

#### Scenario: Git metadata is read-only
- **WHEN** a command in the container tries to write into `.git`
- **THEN** the write fails with a read-only file system error

#### Scenario: Writable Git mount refused
- **WHEN** the image's entry command starts with `.git` mounted writable
- **THEN** it exits with an error before running the command

#### Scenario: Worktree refused
- **WHEN** `scripts/dev` runs from a checkout whose `.git` is a file
- **THEN** it exits with an error that asks for a VM-local clone and starts no container

#### Scenario: No network by default
- **WHEN** a command in the container without `--net` connects to an outside host
- **THEN** the connection fails, while `scripts/dev --net cargo fetch --locked` succeeds

#### Scenario: Low disk stops the build
- **WHEN** the workstation has less free disk than `scripts/disk-check` requires
- **THEN** it exits with an error that says how much is free and needed

### Requirement: One command checks the project
`./check` SHALL run, inside the container, formatting, clippy with warnings as errors,
shellcheck, hadolint, `helm lint --strict`, actionlint, OpenSpec validation, the build, all
tests and the monitoring check, and exit non-zero when any of them fails. `./check security`
SHALL add the dependency-age rule and Trivy's secret, vulnerability and misconfiguration scans.
`./check` SHALL refuse to run outside the container.

#### Scenario: Clean checkout passes
- **WHEN** a contributor runs `scripts/dev ./check` on a clean checkout
- **THEN** every check runs and the command exits 0

#### Scenario: A failing check fails the command
- **WHEN** a file has a formatting error and `./check` runs
- **THEN** the command exits non-zero and names the problem

#### Scenario: Security checks
- **WHEN** a contributor runs `scripts/dev --net ./check security`
- **THEN** the dependency-age rule and the Trivy scans run after the default checks and the command exits 0 when nothing is found

#### Scenario: Refused on the host
- **WHEN** `./check` runs without `STARTER_WORKSPACE=1`
- **THEN** it exits 2 and asks to run inside the development container

### Requirement: Planned changes are verified before archiving
`./flow NAME ready REVIEWED_SHA` SHALL refuse a dirty worktree or a HEAD other than the reviewed
commit, require every task of the change to be done and exactly one PASS evidence row per
scenario, and then run `./check`.

#### Scenario: Stale review refused
- **WHEN** `./flow` runs with a SHA other than HEAD
- **THEN** it exits non-zero and names the commit to review

#### Scenario: Missing evidence refused
- **WHEN** `./flow` runs for a change whose `tasks.md` lacks a PASS row for a scenario
- **THEN** it exits non-zero and names the scenario

### Requirement: Documentation uses the container
README.md, AGENTS.md, CONTRIBUTING.md and the docs SHALL show development commands through
`scripts/dev` and SHALL NOT tell contributors to install Rust or run cargo on their workstation.

#### Scenario: Documented commands
- **WHEN** a reader follows the build, test, local cluster and benchmark commands in the docs
- **THEN** each runs through `scripts/dev`, and the docs list Git and a Docker engine as the only workstation requirements
