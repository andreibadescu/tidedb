# Development and check environment for TideDB. Built by scripts/dev from tools/dev as the context.
# The base is the same digest-pinned Rust image as the production build stage (Dockerfile), so
# the toolchain matches rust-toolchain.toml and no download is needed at run time.
FROM rust:1.100.0-slim-trixie@sha256:24516ae4487ab804e3db145c93f7240e58e225587ab9b7c62ea31a218727bf67 AS base
SHELL ["/bin/sh", "-eu", "-c"]
# Debian packages come from a dated snapshot, so rebuilds get the same versions.
RUN printf '%s\n' \
        'Types: deb' \
        'URIs: https://snapshot.debian.org/archive/debian/20261201T000000Z' \
        'Suites: trixie trixie-updates' \
        'Components: main' \
        'Signed-By: /usr/share/keyrings/debian-archive-keyring.pgp' \
        '' \
        'Types: deb' \
        'URIs: https://snapshot.debian.org/archive/debian-security/20261201T000000Z' \
        'Suites: trixie-security' \
        'Components: main' \
        'Signed-By: /usr/share/keyrings/debian-archive-keyring.pgp' \
        > /etc/apt/sources.list.d/debian.sources \
    && printf 'Acquire::Check-Valid-Until "false";\n' > /etc/apt/apt.conf.d/99snapshot

FROM base AS fetch
# hadolint ignore=DL3008
RUN apt-get update \
    && apt-get install -y --no-install-recommends curl xz-utils \
    && rm -rf /var/lib/apt/lists/*
COPY fetch.sh /usr/local/sbin/fetch.sh
RUN sh /usr/local/sbin/fetch.sh

FROM base
# python3 runs scripts/check-dep-age.sh and scripts/check-monitoring.sh; curl talks to test nodes.
# hadolint ignore=DL3008
RUN apt-get update \
    && apt-get install -y --no-install-recommends curl git jq procps python3 shellcheck \
    && rm -rf /var/lib/apt/lists/*
RUN rustup component add rustfmt clippy
COPY --from=fetch /out/bin/ /usr/local/bin/
COPY --from=fetch /out/node/ /opt/node/
ENV PATH=/opt/node-tools/node_modules/.bin:/opt/node/bin:$PATH
COPY node/package.json node/package-lock.json /opt/node-tools/
WORKDIR /opt/node-tools
RUN npm ci --ignore-scripts --no-audit --no-fund --loglevel=error \
    && npm cache clean --force
# The cache directories are writable by any user: on Linux hosts scripts/dev runs the
# container as the calling user so files in the checkout keep their owner.
RUN git config --system --add safe.directory /workspace \
    && useradd --create-home --uid 1000 --shell /bin/sh dev \
    && mkdir -p /home/dev/.cargo/registry /home/dev/target /home/dev/.cache \
    && chown -R dev:dev /home/dev \
    && chmod 0777 /home/dev /home/dev/.cargo /home/dev/.cargo/registry /home/dev/target /home/dev/.cache
ENV CARGO_HOME=/home/dev/.cargo \
    CARGO_TARGET_DIR=/home/dev/target \
    CARGO_BUILD_JOBS=2 \
    TRIVY_CACHE_DIR=/home/dev/.cache/trivy \
    OPENSPEC_TELEMETRY=0
USER 1000:1000
WORKDIR /workspace
