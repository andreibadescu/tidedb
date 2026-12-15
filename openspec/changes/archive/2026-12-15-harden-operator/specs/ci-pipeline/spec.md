## ADDED Requirements

### Requirement: Dependency policy in CI
The check job SHALL download the pinned cargo-deny release, verify its SHA-256 and run the same
`cargo deny check` as `./check security`. A failure SHALL fail the pipeline.

#### Scenario: Dependency policy step
- **WHEN** the workflow is linted and its check job is compared with `./check security`
- **THEN** actionlint passes, the job pins cargo-deny 0.22.3 by the SHA-256 of its amd64 release asset, and it runs the same cargo-deny command as the `quality` script
