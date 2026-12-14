# TideKV container image.
#
#   docker build -t tidekv .
#   docker run -e TIDEKV_ADVERTISE=<host>:7071 -p 7070:7070 -v tidekv-data:/var/lib/tidekv tidekv
#
# Two stages: the first compiles the release binaries with the pinned toolchain and locked
# dependencies; the second contains only the binaries on a slim Debian base, running as a
# non-root user. Base images are pinned by digest (both were at least 7 days old when chosen).

ARG RUST_IMAGE=rust:1.100.0-slim-trixie@sha256:24516ae4487ab804e3db145c93f7240e58e225587ab9b7c62ea31a218727bf67
ARG RUNTIME_IMAGE=debian:trixie-20261123-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

FROM ${RUST_IMAGE} AS build
# Lower this (e.g. --build-arg CARGO_BUILD_JOBS=1) on machines with little memory.
ARG CARGO_BUILD_JOBS=2
ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS} \
    CARGO_PROFILE_RELEASE_DEBUG=0 \
    CARGO_PROFILE_RELEASE_STRIP=symbols \
    RUSTUP_TOOLCHAIN=1.100.0
WORKDIR /src
COPY . .
# Cache mounts keep the cargo registry and compiled dependencies between builds, so a code
# change only recompiles TideKV itself.
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/src/target,sharing=locked \
    cargo build --release --locked -p tidekv-node -p tidekv-cli \
 && mkdir /out \
 && cp target/release/tidekv-server target/release/tidekv /out/

FROM ${RUNTIME_IMAGE}
ARG VERSION=0.1.0
LABEL org.opencontainers.image.title="TideKV" \
      org.opencontainers.image.description="A distributed, Dynamo-style key-value database written in Rust" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0"
# Apply Debian security updates: the pinned base image is a snapshot, and the image scan in CI
# fails on fixable critical/high vulnerabilities.
RUN apt-get update \
 && apt-get upgrade -y --no-install-recommends \
 && apt-get clean \
 && rm -rf /var/lib/apt/lists/*
RUN groupadd --system --gid 10001 tidekv \
 && useradd --system --uid 10001 --gid 10001 --home-dir /var/lib/tidekv --no-create-home \
        --shell /usr/sbin/nologin tidekv \
 && mkdir -p /var/lib/tidekv \
 && chown 10001:10001 /var/lib/tidekv
COPY --from=build /out/ /usr/local/bin/
# Listen on all interfaces inside the container. TIDEKV_ADVERTISE has no default on purpose:
# the node refuses to start without it rather than advertise an address peers cannot reach.
ENV TIDEKV_DATA_DIR=/var/lib/tidekv \
    TIDEKV_LISTEN=0.0.0.0:7070 \
    TIDEKV_PEER_LISTEN=0.0.0.0:7071 \
    TIDEKV_LOG_FORMAT=json
USER 10001:10001
WORKDIR /var/lib/tidekv
VOLUME ["/var/lib/tidekv"]
EXPOSE 7070 7071
HEALTHCHECK --interval=5s --timeout=3s --start-period=30s --retries=3 \
    CMD ["tidekv", "--node", "127.0.0.1:7070", "--timeout-ms", "2000", "health"]
STOPSIGNAL SIGTERM
ENTRYPOINT ["tidekv-server"]
