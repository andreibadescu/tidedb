#!/usr/bin/env bash
# Full local verification: formatting, lints, tests and the dependency age rule.
# The same steps a CI pipeline should run. The chaos test is separate (see docs/testing.md).
set -euo pipefail
cd "$(dirname "$0")/.."
step() { printf '\n==> %s\n' "$*"; }
step "cargo fmt --all --check";                              cargo fmt --all --check
step "cargo clippy --workspace --all-targets -- -D warnings"; cargo clippy --workspace --all-targets -- -D warnings
step "cargo test --workspace";                               cargo test --workspace
step "scripts/check-dep-age.sh";                             scripts/check-dep-age.sh
printf '\nall checks passed\n'
