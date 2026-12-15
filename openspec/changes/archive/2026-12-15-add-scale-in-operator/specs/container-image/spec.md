## MODIFIED Requirements

### Requirement: Reproducible multi-stage build
The image SHALL be built from the repository with `docker build .`. A build stage compiles the release binaries with the pinned Rust toolchain and the locked dependencies. A runtime stage contains only the binaries and their runtime libraries. Both base images SHALL be pinned by digest.

#### Scenario: Build from a clean checkout
- **WHEN** `docker build -t tidedb .` runs in a clean checkout
- **THEN** the build succeeds, the image contains `/usr/local/bin/tidedb-server`, `/usr/local/bin/tidedb` and `/usr/local/bin/tidedb-operator`, and it contains no Rust toolchain or source code
