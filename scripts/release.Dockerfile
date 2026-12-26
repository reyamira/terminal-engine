# The one build environment for release files: Ubuntu 24.04, glibc 2.39, Linux x86-64.
# scripts/build-release.sh sends no build context, so this file alone selects the tools.
FROM rust:1.96.0-slim-bookworm@sha256:4732ca96fd086cb9be682050c3f0176288eebaac2b80aa2bcefccfaf198e1950 AS rust
RUN rustup target add wasm32-unknown-unknown
RUN cargo install wasm-bindgen-cli --version 0.2.130 --locked --root /tools
ARG GIHON_VERSION=0.1.3
RUN cargo install gihon --version "$GIHON_VERSION" --locked --root /tools

FROM golang:1.24.0-bookworm@sha256:b970e6d47c09fdd34179acef5c4fecaf6410f0b597a759733b3cbea04b4e604a AS go
FROM node:22.14.0-bookworm-slim@sha256:1c18d9ab3af4585870b92e4dbc5cac5a0dc77dd13df1a5905cea89fc720eb05b AS node

FROM ubuntu:24.04@sha256:541f4bc68ba6724c7bbf055e3f8e9fd1be134f690a5521a22e7904249ed82f09
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      binutils build-essential ca-certificates curl git ncurses-bin pkg-config python3 python3-venv rsync util-linux xz-utils \
    && rm -rf /var/lib/apt/lists/*
RUN python3 -m venv /opt/python \
    && /opt/python/bin/pip install --no-cache-dir build==1.2.2.post1 packaging==25.0 setuptools==80.9.0 wheel==0.45.1
# Zig asks automatic users to try the community mirrors first. The checksum decides which archive is valid.
RUN archive=zig-x86_64-linux-0.17.1.tar.xz; \
    checksum='3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a  /tmp/zig.tar.xz'; \
    for source in https://pkg.hexops.org/zig https://pkg.earth/zig https://ziglang.org/download/0.17.1; do \
      curl --fail --location --connect-timeout 10 --speed-limit 262144 --speed-time 15 \
        --output /tmp/zig.tar.xz "$source/$archive?source=terminal-engine" \
        && sha256sum --check <<< "$checksum" && break; \
    done; \
    sha256sum --check <<< "$checksum"; \
    mkdir /opt/zig; tar -xJf /tmp/zig.tar.xz --strip-components=1 -C /opt/zig; rm /tmp/zig.tar.xz
COPY --from=node /usr/local/include/node /usr/local/include/node
COPY --from=node /usr/local/lib/node_modules /usr/local/lib/node_modules
COPY --from=node /usr/local/bin /usr/local/bin
COPY --from=go /usr/local/go/bin/gofmt /usr/local/bin/gofmt
COPY --from=rust /usr/local/rustup /opt/rustup
COPY --from=rust /usr/local/cargo/bin /opt/cargo/bin
COPY --from=rust /tools/bin /usr/local/bin

# build-release.sh mounts the caches at /cache and runs as the calling user.
ENV PATH=/opt/python/bin:/opt/cargo/bin:/opt/zig:/usr/local/bin:/usr/bin:/bin \
    RUSTUP_HOME=/opt/rustup RUSTUP_TOOLCHAIN=1.96.0 HOME=/cache/home \
    CARGO_HOME=/cache/cargo-home CARGO_TARGET_DIR=/cache/cargo CARGO_INCREMENTAL=0 \
    ZIG_GLOBAL_CACHE_DIR=/cache/zig TE_ZIG_BUILD_CACHE=/cache/ghostty \
    TE_GHOSTTY_ARCHIVE_CACHE=/cache/archives \
    npm_config_cache=/cache/npm PYTHONDONTWRITEBYTECODE=1
WORKDIR /work
