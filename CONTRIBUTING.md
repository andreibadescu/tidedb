# Contributing to TideDB

Thanks for your interest. TideDB is a personal project, but issues and pull requests are welcome.

## Build and test

You need Git and a Docker engine (Colima on macOS). Everything else (the Rust toolchain pinned
in `rust-toolchain.toml`, Helm, the linters, Trivy, cargo-deny, the OpenSpec CLI) is in the development
container that `scripts/dev` builds from `tools/dev/` and runs without network unless `--net` is
given.

```bash
scripts/dev --net cargo fetch --locked   # download crates once
scripts/dev ./check                      # formatting, clippy (-D warnings), lints, specs, build, all tests
scripts/dev --net ./check security       # plus dependency age, licences and advisories (cargo-deny), Trivy scans
scripts/dev                              # a shell; then scripts/cluster.sh up for a local 3-node cluster
```

| Change touches | Also run |
|---|---|
| Dashboards, alerts, metrics, the chart or workflows | covered by `./check` (monitoring check, `helm lint`, chart render checks, actionlint) |
| `Dockerfile` | `docker buildx build --load -t tidedb:local . && scripts/check-image.sh` |
| `deploy/compose/` | `scripts/vm-check compose` (the compose check in a disposable test VM) |
| `deploy/helm/` or Kubernetes behaviour | `scripts/vm-check k8s` (the kind end-to-end test in a disposable test VM); for TLS, authentication and the operator, `scripts/vm-check k8s-secure` |
| `crates/tidedb-operator/` | `scripts/dev cargo test -p tidedb-operator` (decision rules, the operator against real nodes, health endpoints, the flag table in docs/deployment.md); after changing the resource's types, regenerate the chart's CRD with `scripts/dev cargo run -q -p tidedb-operator -- crd > deploy/helm/tidedb/crds/tidedbclusters.yaml`; then `scripts/vm-check k8s-secure` |
| TLS (`tls.rs`, `http.rs`, `transport.rs`, the CLI's TLS) | `scripts/dev cargo test -p tidedb-node --test tls` and `-p tidedb-cli`; images: `scripts/check-image.sh` step 5 |
| Authentication (`auth.rs`, the CLI's tokens) | `scripts/dev cargo test -p tidedb-node --test auth --test process` and `-p tidedb-cli` |
| Backups (`snapshot.rs`, `backup.rs`, `s3.rs`, the engine's snapshots) | `scripts/dev cargo test -p tidedb-storage --lib snapshot`, `-p tidedb-node --test backups` and `-p tidedb-cli --test backup`; then `scripts/vm-check backup` (a real S3-compatible server) |
| Scans (`scan.rs`, the engine's `scan_page`, `tidedb scan`) | `scripts/dev cargo test -p tidedb-storage` (the model test pages the whole ring), `-p tidedb-node --lib scan --test scan` and `-p tidedb-cli --test cli scan` |
| Replication, membership or repair | `scripts/dev cargo test -p tidedb-node --test chaos -- --ignored` |

CI runs all of this on every pull request (see `.github/workflows/ci.yml`).

## How changes are planned

Behaviour is specified with [OpenSpec](https://github.com/Fission-AI/OpenSpec): the current
requirements and their scenarios live in `openspec/specs/`, and every change that alters behaviour
starts as a proposal in `openspec/changes/<name>/` (proposal, spec delta, design, tasks). When it
is implemented, every new scenario gets a test (mapped in `docs/testing.md`) and a PASS evidence
row in the change's `tasks.md`; after an independent review, `scripts/dev ./flow NAME ready SHA`
verifies the reviewed commit and the change is archived into the specs. Small fixes and documentation changes don't need a proposal.

## Conventions

- **Dependencies:** pin direct dependencies with `=` to versions published at least 7 days ago;
  `scripts/check-dep-age.sh` checks the whole `Cargo.lock`, and cargo-deny (`deny.toml`) checks
  licences, RustSec advisories and sources (see [SECURITY.md](SECURITY.md)). Container images are
  pinned by digest and GitHub Actions by commit SHA.
- **Tests:** cluster behaviour is tested with real nodes in one process
  (`crates/tidedb-node/tests/common/cluster.rs`); wait for conditions with deadlines, never with
  fixed sleeps. A test that guards a guarantee should fail when the guarantee is broken; try it.
- **Docs:** explain concepts in plain words. Keep `docs/operations.md` (configuration reference) and
  `docs/testing.md` (scenario-to-test map) in sync; a test checks the configuration table.
- **Commits:** one logical change per commit, with a message that explains why. Commits and
  release tags on `main` are signed and show as Verified on GitHub.

## Reporting bugs

Open an issue with the TideDB version (`tidedb-server --version`), how you run it (binary,
compose, Helm), what you did, what you expected and what happened, plus relevant logs
(`--log-format json` helps). For security problems see [SECURITY.md](SECURITY.md).
