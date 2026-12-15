# ci-pipeline Specification

## Purpose

Automates quality gates and delivery: every change is checked, the container image is built and scanned, the chart is tested on a real Kubernetes cluster, images are published, and a chaos test runs nightly.

## Requirements

### Requirement: Quality gates on every change
For every pull request and every push to `main`, the pipeline SHALL run formatting, lint, the full test suite and the dependency-age check. A failure in any of them SHALL fail the pipeline.

#### Scenario: Lint failure blocks a pull request
- **WHEN** a pull request introduces a clippy warning
- **THEN** the check job fails and the pull request shows a failed status

### Requirement: Image build and vulnerability scan
The pipeline SHALL build the container image and scan it with Trivy. It SHALL fail on any critical or high vulnerability that has a fix available.

#### Scenario: Image is scanned
- **WHEN** the pipeline runs
- **THEN** the image job builds the image and runs a Trivy scan whose result decides whether the job passes

### Requirement: Kubernetes end-to-end test
The pipeline SHALL lint the Helm chart and run the kind end-to-end test against the image built in the same run.

#### Scenario: Chart tested on kind
- **WHEN** the pipeline runs
- **THEN** a job creates a kind cluster, loads the image, runs `scripts/k8s-e2e.sh` and fails if any step fails

### Requirement: Publishing
On pushes to `main` and on `v*` tags, the pipeline SHALL push the scanned image to GitHub Container Registry, tagged with the commit SHA, `main` or the version. Pull requests SHALL NOT publish anything.

#### Scenario: Tag release
- **WHEN** a tag `v0.2.0` is pushed
- **THEN** the image is published as `ghcr.io/<owner>/tidedb:0.2.0` and `:sha-<commit>`

### Requirement: Supply-chain hygiene
Every third-party action SHALL be pinned to a full commit SHA. Jobs SHALL run with read-only repository permissions unless they need more. The workflow SHALL pass `actionlint`.

#### Scenario: Workflow lint
- **WHEN** actionlint runs on `.github/workflows/`
- **THEN** it reports no errors and every `uses:` reference ends in a 40-character commit SHA

### Requirement: Nightly chaos test
The pipeline SHALL run the chaos test on a nightly schedule and on manual request, with a longer duration than the local default. It SHALL print the seed so failures can be reproduced.

#### Scenario: Scheduled run
- **WHEN** the nightly schedule triggers
- **THEN** the chaos job runs `cargo test -p tidedb-node --test chaos -- --ignored` with `CHAOS_SECS` set and its log contains the seed

### Requirement: Dependency policy in CI
The check job SHALL download the pinned cargo-deny release, verify its SHA-256 and run the same
`cargo deny check` as `./check security`. A failure SHALL fail the pipeline.

#### Scenario: Dependency policy step
- **WHEN** the workflow is linted and its check job is compared with `./check security`
- **THEN** actionlint passes, the job pins cargo-deny 0.22.3 by the SHA-256 of its amd64 release asset, and it runs the same cargo-deny command as the `quality` script
