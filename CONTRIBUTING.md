# Contributing to TideDB

Thanks for your interest. TideDB is a personal project, but issues and pull requests are welcome.

## Build and test

You need Rust (the exact toolchain is pinned in `rust-toolchain.toml`; `rustup` installs it
automatically) and, for the container and Kubernetes checks, Docker, Helm and kind.

```bash
cargo build --workspace
scripts/verify.sh            # formatting, clippy (-D warnings), all tests, dependency age
scripts/cluster.sh up        # a local 3-node cluster to try changes by hand
```

| Change touches | Also run |
|---|---|
| Dashboards, alerts or metrics | `scripts/check-monitoring.sh` |
| `Dockerfile` | `docker buildx build --load -t tidedb:local . && scripts/check-image.sh` |
| `deploy/compose/` | `scripts/check-compose.sh` |
| `deploy/helm/` or Kubernetes behaviour | `helm lint --strict deploy/helm/tidedb && scripts/k8s-e2e.sh` |
| `.github/workflows/` | `actionlint` (see docs/deployment.md#cicd) |
| Replication, membership or repair | `cargo test -p tidedb-node --test chaos -- --ignored` |

CI runs all of this on every pull request (see `.github/workflows/ci.yml`).

## How changes are planned

Behaviour is specified with [OpenSpec](https://github.com/Fission-AI/OpenSpec): the current
requirements and their scenarios live in `openspec/specs/`, and every change that alters behaviour
starts as a proposal in `openspec/changes/<name>/` (proposal, spec delta, design, tasks). When it
is implemented, every new scenario gets a test (mapped in `docs/testing.md`) and the change is
archived into the specs. Small fixes and documentation changes don't need a proposal.

## Conventions

- **Dependencies:** pin direct dependencies with `=` to versions published at least 7 days ago;
  `scripts/check-dep-age.sh` checks the whole `Cargo.lock`. Container images are pinned by digest
  and GitHub Actions by commit SHA.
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
