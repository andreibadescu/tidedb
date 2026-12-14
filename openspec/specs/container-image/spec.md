# container-image Specification

## Purpose

Defines the TideKV container image: how it is built, what it contains and how it behaves at runtime, so it can run unchanged under Docker, docker compose and Kubernetes.

## Requirements

### Requirement: Reproducible multi-stage build
The image SHALL be built from the repository with `docker build .`. A build stage compiles the release binaries with the pinned Rust toolchain and the locked dependencies. A runtime stage contains only the binaries and their runtime libraries. Both base images SHALL be pinned by digest.

#### Scenario: Build from a clean checkout
- **WHEN** `docker build -t tidekv .` runs in a clean checkout
- **THEN** the build succeeds, the image contains `/usr/local/bin/tidekv-server` and `/usr/local/bin/tidekv`, and it contains no Rust toolchain or source code

### Requirement: Secure runtime defaults
The container SHALL run as a non-root user (UID 10001) and SHALL work with a read-only root filesystem when `/var/lib/tidekv` is writable. Its default command SHALL be `tidekv-server`, configured to listen on all interfaces and log JSON.

#### Scenario: Non-root with a read-only root filesystem
- **WHEN** the image is run with `--read-only`, a volume at `/var/lib/tidekv` and `TIDEKV_ADVERTISE` set
- **THEN** the node starts as UID 10001, becomes ready and stores its data in the volume

### Requirement: Configuration through the environment
Every node setting SHALL be configurable through `TIDEKV_*` environment variables in the container. Starting with a wildcard peer address and no `TIDEKV_ADVERTISE` SHALL fail with a message that says to set it.

#### Scenario: Missing advertise address
- **WHEN** the image is run without `TIDEKV_ADVERTISE`
- **THEN** the container exits with a non-zero code and an error mentioning `--advertise`

### Requirement: Health check and graceful stop
The image SHALL declare a health check that runs `tidekv health` against the local node. `docker stop` SHALL shut the node down gracefully: it drains, flushes and exits with code 0.

#### Scenario: Health status
- **WHEN** a container from the image has started and its node is ready
- **THEN** `docker inspect` reports the container as `healthy`

#### Scenario: Graceful stop keeps data
- **WHEN** data is written, the container is stopped with `docker stop`, and a new container is started on the same volume
- **THEN** the first container exited with code 0 and the data is readable from the new one

### Requirement: Small image
The runtime image SHALL be smaller than 150 MB.

#### Scenario: Image size
- **WHEN** the image is built
- **THEN** `docker image inspect` reports a size under 150 MB
