# syntax=docker/dockerfile:1
# Match the stable Linux gate's Ubuntu 24.04 / glibc 2.39 capture environment.
FROM rust:1.96.0-slim-bookworm@sha256:4732ca96fd086cb9be682050c3f0176288eebaac2b80aa2bcefccfaf198e1950 AS rust
FROM golang:1.24.0-bookworm@sha256:b970e6d47c09fdd34179acef5c4fecaf6410f0b597a759733b3cbea04b4e604a AS go
FROM node:22.14.0-bookworm-slim@sha256:1c18d9ab3af4585870b92e4dbc5cac5a0dc77dd13df1a5905cea89fc720eb05b AS node
FROM eclipse-temurin:21.0.9_10-jdk-noble@sha256:f3f6ba56a9ab68c1e99310d3b06bd1279ed03db00c581d8e22bb2e65d6ce8fa4 AS java
FROM mcr.microsoft.com/dotnet/sdk:10.0.405-noble@sha256:75e4e163eab3277548a21815b44d3ac4aef3ecfd86150ab7543ba9074555dc2e AS dotnet
FROM swift:6.2.1-noble@sha256:0e4716bd34384d22963a63afbdbc93be3129dfd0753185aa1ded27755abdcae8

SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
RUN printf 'Acquire::Retries "3";\nAcquire::http::Timeout "20";\nAcquire::https::Timeout "20";\n' > /etc/apt/apt.conf.d/80-network \
    && apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      binutils build-essential ca-certificates curl fontconfig git libfreetype6 libicu74 \
      libssl3t64 pkg-config python3 python3-venv time unzip util-linux vim xz-utils zlib1g \
    && rm -rf /var/lib/apt/lists/*
COPY --from=rust /usr/local/rustup /opt/rustup
COPY --from=rust /usr/local/cargo/bin /opt/cargo/bin
COPY --from=go /usr/local/go /opt/go
COPY --from=node /usr/local/bin/node /opt/node/bin/node
COPY --from=node /usr/local/lib/node_modules /opt/node/lib/node_modules
COPY --from=node /usr/local/include/node /opt/node/include/node
COPY --from=java /opt/java/openjdk /opt/java
COPY --from=dotnet /usr/share/dotnet /opt/dotnet
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /opt/node/bin/npm \
    && ln -s ../lib/node_modules/npm/bin/npx-cli.js /opt/node/bin/npx \
    && mkdir -p /opt/zig /opt/native/downloads
# The build context is empty. Keep these sources, limits and pins equal to those of scripts/install_zig.py.
RUN archive=zig-x86_64-linux-0.17.1.tar.xz; \
    checksum='3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a  /tmp/zig.tar.xz'; \
    for source in https://pkg.hexops.org/zig https://pkg.earth/zig https://pkg.alexrp.com/zig \
        https://zig.linus.dev/zig https://ziglang.org/download/0.17.1; do \
      curl --fail --location --proto =https --connect-timeout 10 --speed-limit 262144 --speed-time 15 --max-time 150 \
        "$source/$archive?source=terminal-engine" -o /tmp/zig.tar.xz && echo "$checksum" | sha256sum --check - && break; \
    done; \
    echo "$checksum" | sha256sum --check -; \
    tar -xJf /tmp/zig.tar.xz --strip-components=1 -C /opt/zig; \
    rm /tmp/zig.tar.xz
# One layer for each download: Docker keeps the finished ones when a later one fails.
RUN curl --fail --location --retry 3 --connect-timeout 15 --speed-limit 102400 --speed-time 30 --max-time 300 \
      https://github.com/JetBrains/kotlin/releases/download/v2.1.20/kotlin-compiler-2.1.20.zip -o /tmp/kotlin.zip \
    && echo 'a118197b0de55ffab2bc8d5cd03a5e39033cfb53383d6931bc761dec0784891a  /tmp/kotlin.zip' | sha256sum --check - \
    && unzip -q /tmp/kotlin.zip -d /opt/native && rm /tmp/kotlin.zip
# Maven Central can reject shared addresses with HTTP 429. Google hosts a mirror.
RUN path=net/java/dev/jna/jna/5.18.1/jna-5.18.1.jar \
    && fetch() { curl --fail --location --retry 2 --retry-max-time 30 --connect-timeout 10 --max-time 60 "$1/$path" -o /opt/native/downloads/jna-5.18.1.jar; } \
    && { fetch https://repo.maven.apache.org/maven2 || fetch https://maven-central.storage-download.googleapis.com/maven2; } \
    && echo '260c4b1e22b1db9e110ee441c4f13ce115f841fa48c41d78750986214b395557  /opt/native/downloads/jna-5.18.1.jar' | sha256sum --check -
RUN python3 -m venv /opt/python-tools \
    && /opt/python-tools/bin/python -m pip --disable-pip-version-check install --timeout 30 --retries 3 \
      pip==25.1.1 build==1.2.2.post1 packaging==25.0 setuptools==80.9.0 wheel==0.45.1 pyproject-hooks==1.2.0 \
    && rm -rf /root/.cache

ENV PATH="/opt/python-tools/bin:/opt/cargo/bin:/opt/zig:/opt/go/bin:/opt/node/bin:/opt/dotnet:/opt/java/bin:/opt/native/kotlinc/bin:${PATH}" \
    RUSTUP_HOME=/opt/rustup RUSTUP_TOOLCHAIN=1.96.0 \
    PYTHON=/opt/python-tools/bin/python DOTNET_ROOT=/opt/dotnet JAVA_HOME=/opt/java \
    JNA_JAR=/opt/native/downloads/jna-5.18.1.jar \
    HOME=/cache/home CARGO_HOME=/cache/cargo-home CARGO_TARGET_DIR=/cache/cargo \
    ZIG_GLOBAL_CACHE_DIR=/cache/zig npm_config_cache=/cache/npm \
    DOTNET_CLI_HOME=/cache/dotnet NUGET_PACKAGES=/cache/nuget GOCACHE=/cache/go GOTOOLCHAIN=local \
    CARGO_INCREMENTAL=0 CARGO_PROFILE_RELEASE_OPT_LEVEL=0 LIBGHOSTTY_VT_SYS_OPTIMIZE=ReleaseFast \
    DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_SKIP_FIRST_TIME_EXPERIENCE=1 DOTNET_NOLOGO=1 \
    PYTHONDONTWRITEBYTECODE=1 GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
WORKDIR /work
ENTRYPOINT []
CMD ["bash"]
