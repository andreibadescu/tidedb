## MODIFIED Requirements

### Requirement: Development commands run in a pinned container
`scripts/dev [--net] [COMMAND...]` SHALL run the command, or a shell when none is given, in a
container built from `tools/dev/`. The base image SHALL be pinned by its multi-architecture index
digest, every downloaded tool SHALL be checked against a SHA-256 sum for arm64 and amd64, and the
image SHALL be tagged with a hash of every file in `tools/dev/` and rebuilt only when that tag is
missing, removing the superseded image.

#### Scenario: Tools from the pinned image
- **WHEN** a contributor runs `scripts/dev` with a command that prints the tool versions
- **THEN** it reports Rust 1.100.0 with rustfmt and clippy, Helm 4.3.2, actionlint, hadolint, shellcheck, Trivy, RTK, cargo-deny 0.22.3, Python and the OpenSpec CLI, all from the image

#### Scenario: Rebuilt when inputs change
- **WHEN** a file under `tools/dev/` changes or is added and `scripts/dev` runs
- **THEN** a new image tagged with the hash of the inputs is built and the previous `tidedb-dev` image is removed

## ADDED Requirements

### Requirement: Dependency licences and advisories
`./check security` SHALL check every package in `Cargo.lock` with cargo-deny against `deny.toml`:
its licence SHALL be satisfiable from an allow-list of permissive licences, each used by at least
one package; it SHALL have no RustSec advisory (vulnerability, unsound, unmaintained or yanked)
unless `deny.toml` ignores that advisory with a reason; and it SHALL come from crates.io.

#### Scenario: Licence outside the allow-list refused
- **WHEN** a licence that a dependency needs is removed from the allow-list and cargo-deny runs
- **THEN** the check fails naming the licence and the crates that need it

#### Scenario: Known vulnerability refused
- **WHEN** `Cargo.lock` holds a crate version with a RustSec vulnerability and `scripts/dev --net ./check security` runs
- **THEN** the command fails naming the advisory and the crate, and passes once the crate is updated to a fixed version
