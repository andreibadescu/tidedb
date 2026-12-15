# Proposal: develop and check TideDB in a pinned container

## Why

Every development command in the README (`cargo build`, `cargo test`, `scripts/verify.sh`, the
local cluster) runs on the workstation, so contributors need Rust and other tools installed on
their machine, and a build script or a dependency's build step runs with full access to it. The
owner's rule is that nothing is developed or installed on the macOS host. There is also no single
command that runs every check a change needs, and nothing that checks a planned change has a
recorded result for each scenario before it is called done.

## What changes

- `scripts/dev [--net] [COMMAND...]` runs a command (or a shell) in a development container built
  from `tools/dev/`: the Rust image pinned by its multi-architecture index digest, the toolchain
  from `rust-toolchain.toml`, and Helm, actionlint, hadolint, shellcheck, Trivy, RTK, Node.js and
  the OpenSpec CLI pinned by version and SHA-256. It runs as a non-root user with every Linux
  capability dropped and `no-new-privileges`, mounts the checkout writable and its `.git`
  read-only, and has no network unless `--net` is given. It uses 2 CPUs and
  `CARGO_BUILD_JOBS=2`, because the Colima VM is shared with other projects.
- `./check [fast | style | security]` runs every project check through `quality`: formatting,
  clippy, shellcheck, hadolint, `helm lint`, actionlint, OpenSpec validation, the build, all tests
  and the monitoring check; `security` adds the dependency-age rule and a Trivy scan for secrets,
  vulnerabilities and misconfigurations. `./check` and `./flow` come unchanged from the
  project-starter template.
- `./flow NAME ready REVIEWED_SHA` verifies a planned change before it is archived: a clean,
  reviewed commit, every task done and one PASS evidence row per scenario, then `./check`.
- The scripts find build output through `CARGO_TARGET_DIR`, so the local cluster and the
  monitoring check work in the container; shellcheck and hadolint findings in existing scripts
  and the `Dockerfile` are fixed.
- README, AGENTS.md, CONTRIBUTING.md and the docs run development commands through `scripts/dev`.

## Who benefits

Contributors get every tool from one command with nothing installed locally; reviewers and the
owner get one gate (`./flow`) that proves a change was checked and every scenario has evidence.

## Out of scope

- The compose stack and the kind end-to-end test still need a separate, share-free test VM; that
  is the next change. Until then they run only in CI.
- The CI workflow keeps running cargo directly on GitHub's disposable runners; moving it to
  `scripts/dev` cannot be verified without pushing, which this change does not do.
- Tokrim is left out of the image until one of its releases is at least 7 days old.
