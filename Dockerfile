# TideDB container image.
#
#   docker build -t tidedb .
#   docker run -e TIDEDB_ADVERTISE=<host>:7071 -p 7070:7070 -v tidedb-data:/var/lib/tidedb tidedb
#
# Two stages: the first compiles the release binaries with the pinned toolchain and locked
# dependencies; the second contains only the binaries (the node, the CLI and the Kubernetes
# operator) on a slim Debian base, running as a non-root user. Base images are pinned by digest (both were at least 7 days old when chosen).

ARG RUST_IMAGE=rust:1.100.0-slim-trixie@sha256:24516ae4487ab804e3db145c93f7240e58e225587ab9b7c62ea31a218727bf67
ARG RUNTIME_IMAGE=debian:trixie-20261123-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

# The build stage runs on the build machine's own architecture and cross-compiles for the target
# (linux/amd64 or linux/arm64), so a multi-architecture build does not emulate the whole compile.
FROM --platform=$BUILDPLATFORM ${RUST_IMAGE} AS build
# pipefail: a failing command on the left of a pipe fails the step.
SHELL ["/bin/bash", "-o", "pipefail", "-c"]
ARG TARGETARCH
# Lower this (e.g. --build-arg CARGO_BUILD_JOBS=1) on machines with little memory.
ARG CARGO_BUILD_JOBS=2
ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS} \
    CARGO_PROFILE_RELEASE_DEBUG=0 \
    CARGO_PROFILE_RELEASE_STRIP=symbols \
    RUSTUP_TOOLCHAIN=1.100.0
# Pick the Rust target; when it differs from the build machine, install a cross compiler and the
# target's standard library. The cross tools link the binaries and compile the C and assembly
# parts of ring, the cryptography library behind TLS. They are not version-pinned: Debian drops
# superseded versions.
# hadolint ignore=DL3008
RUN set -eux; \
    case "$TARGETARCH" in \
      amd64) target=x86_64-unknown-linux-gnu; gnu=x86-64-linux-gnu ;; \
      arm64) target=aarch64-unknown-linux-gnu; gnu=aarch64-linux-gnu ;; \
      *) echo "unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    echo "$target" > /rust-target; \
    if [ "$(rustc -vV | sed -n 's/^host: //p')" != "$target" ]; then \
      apt-get update; \
      apt-get install -y --no-install-recommends "gcc-$gnu" "libc6-dev-$TARGETARCH-cross"; \
      rm -rf /var/lib/apt/lists/*; \
      rustup target add "$target"; \
    fi
WORKDIR /src
COPY . .
# Cache mounts keep the cargo registry and compiled dependencies between builds, so a code
# change only recompiles TideDB itself.
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/src/target,sharing=locked \
    set -eux; \
    target=$(cat /rust-target); \
    if [ "$(rustc -vV | sed -n 's/^host: //p')" != "$target" ]; then \
      export "CARGO_TARGET_$(echo "$target" | tr 'a-z-' 'A-Z_')_LINKER=${target%%-unknown-linux-gnu}-linux-gnu-gcc"; \
      export "CC_$(echo "$target" | tr - _)=${target%%-unknown-linux-gnu}-linux-gnu-gcc"; \
    fi; \
    cargo build --release --locked --target "$target" -p tidedb-node -p tidedb-cli -p tidedb-operator; \
    mkdir /out; \
    cp "target/$target/release/tidedb-server" "target/$target/release/tidedb" \
       "target/$target/release/tidedb-operator" /out/

FROM ${RUNTIME_IMAGE}
ARG VERSION=0.3.0
LABEL org.opencontainers.image.title="TideDB" \
      org.opencontainers.image.description="A distributed, leaderless key-value database written in Rust" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0"
# Apply Debian security updates: the pinned base image is a snapshot, and the image scan in CI
# fails on fixable critical/high vulnerabilities. CA certificates let the CLI reach object
# storage over HTTPS (tidedb cluster snapshot --to s3://...). Not version-pinned: Debian drops
# superseded versions, and the upgrade above already takes the current ones.
# hadolint ignore=DL3008
RUN apt-get update \
 && apt-get upgrade -y --no-install-recommends \
 && apt-get install -y --no-install-recommends ca-certificates \
 && apt-get clean \
 && rm -rf /var/lib/apt/lists/*
RUN groupadd --system --gid 10001 tidedb \
 && useradd --system --uid 10001 --gid 10001 --home-dir /var/lib/tidedb --no-create-home \
        --shell /usr/sbin/nologin tidedb \
 && mkdir -p /var/lib/tidedb \
 && chown 10001:10001 /var/lib/tidedb
COPY --from=build /out/ /usr/local/bin/
# Listen on all interfaces inside the container. TIDEDB_ADVERTISE has no default on purpose:
# the node refuses to start without it rather than advertise an address peers cannot reach.
# TIDEDB_NODE is the address the CLI (and the health check) talks to; with TLS on the client API
# set it to https://localhost:7070 and TIDEDB_CA_CERT to the CA certificate.
ENV TIDEDB_DATA_DIR=/var/lib/tidedb \
    TIDEDB_LISTEN=0.0.0.0:7070 \
    TIDEDB_PEER_LISTEN=0.0.0.0:7071 \
    TIDEDB_LOG_FORMAT=json \
    TIDEDB_NODE=127.0.0.1:7070
USER 10001:10001
WORKDIR /var/lib/tidedb
VOLUME ["/var/lib/tidedb"]
EXPOSE 7070 7071
HEALTHCHECK --interval=5s --timeout=3s --start-period=30s --retries=3 \
    CMD ["tidedb", "--timeout-ms", "2000", "health"]
STOPSIGNAL SIGTERM
ENTRYPOINT ["tidedb-server"]
