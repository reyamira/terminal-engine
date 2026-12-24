#!/usr/bin/env bash
# Run one stage of the native C and Python check in Alpine. These are real musl processes, never a glibc-hosted
# cross compile. scripts/native_platforms.py declares the stages, and `tools` prints the tool identity of the image.
set -euo pipefail
root=$(cd -P "$(dirname "$0")/.." && pwd)
cd "$root"
target=x86_64-unknown-linux-musl
if [[ ${1:-} != --inside ]]; then
    [[ ${1:-} == tools || ( $# == 2 && $2 == "$target" && -n ${GIHON_OUTPUT:-} ) ]] || {
        echo 'Gihon runs this producer. Use: python3 scripts/native_platforms.py check native --musl --output NEW_DIRECTORY' >&2
        exit 2
    }
    [[ $(uname -s):$(uname -m) == Linux:x86_64 ]] || { echo 'This musl check requires a Linux x86_64 Docker host.' >&2; exit 2; }
    source scripts/alpine-container.sh
    # Alpine Python cannot install build requirements into its managed system environment.
    image=$(te_alpine_image rust:1.96-alpine3.23@sha256:addffc00fc29651ab600b411be00775753252125b017a92513f76ca12c0b9624 \
        'apk add --no-cache bash build-base linux-headers binutils curl xz python3 py3-pip py3-virtualenv ca-certificates vim && python3 -m venv /opt/python-tools && /opt/python-tools/bin/python -m pip install --no-cache-dir build==1.2.2.post1 packaging==25.0 setuptools==80.9.0 wheel==0.45.1')
    if [[ $1 == tools ]]; then
        te_alpine_tools "$image"
        exit
    fi
    # Allow 3 GB for each worker. The default leaves a shared workstation usable.
    cpus=${TE_MUSL_CPUS:-2}
    [[ $cpus =~ ^[1-9][0-9]*$ ]] || { echo 'TE_MUSL_CPUS must be a positive integer.' >&2; exit 2; }
    memory=$((cpus * 3))g
    OPTIONS=(--cpus="$cpus" --memory="$memory" --memory-swap="$memory" -e CARGO_BUILD_JOBS="$cpus"
        -e CARGO_INCREMENTAL=0 -e CARGO_PROFILE_RELEASE_OPT_LEVEL="${CARGO_PROFILE_RELEASE_OPT_LEVEL:-0}"
        -e LIBGHOSTTY_VT_SYS_CPU -e LIBGHOSTTY_VT_SYS_OPTIMIZE
        -e CARGO_HOME=/state/cargo-home)
    te_alpine_run "$image" "$root" "${TE_NATIVE_CHECKOUT:?}/target/native-platform/native-$target" \
        bash scripts/check-native-musl.sh --inside "$1"
    exit
fi
(($# == 2)) || exit 2
stage=$2
mkdir -p "$CARGO_HOME"
export PATH=/opt/python-tools/bin:$PATH
export RUSTFLAGS='-C target-feature=-crt-static -C relocation-model=pic'
if [[ $stage == library ]]; then
    # Verify the archive on each run, then extract it again. Never execute a restored compiler.
    version=$(sed -n 's/^pub const ZIG_VERSION: &str = "\([^"]*\)";.*/\1/p' crates/native/libghostty-vt-sys/native/inputs.rs)
    # From https://ziglang.org/download/index.json. Change it together with ZIG_VERSION.
    zig_checksum=3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a
    zig=/state/zig-$version
    downloads=/state/downloads
    mkdir -p "$downloads"
    zig_archive=$downloads/zig-$version-x86_64-linux.tar.xz
    if [[ ! -f $zig_archive ]]; then
        curl --fail --location --retry 3 --connect-timeout 30 --max-time 300 \
            "https://ziglang.org/download/$version/zig-x86_64-linux-$version.tar.xz" --output "$zig_archive.download"
        mv "$zig_archive.download" "$zig_archive"
    fi
    printf '%s  %s\n' "$zig_checksum" "$zig_archive" | sha256sum -c -
    rm -rf "$zig"
    mkdir "$zig"
    tar -xJf "$zig_archive" --strip-components=1 -C "$zig"
    export PATH=$zig:$PATH
    [[ $(zig version) == "$version" ]] || { echo 'Unexpected Zig compiler version.' >&2; exit 1; }
    commit=$(sed -n 's/^pub const GHOSTTY_COMMIT: &str = "\([^"]*\)";.*/\1/p' crates/native/libghostty-vt-sys/native/inputs.rs)
    checksum=$(sed -n 's/^pub const ARCHIVE_SHA256: &str = "\([^"]*\)";.*/\1/p' crates/native/libghostty-vt-sys/native/inputs.rs)
    export GHOSTTY_SOURCE_ARCHIVE=$downloads/ghostty-$commit.tar.gz
    if [[ ! -f $GHOSTTY_SOURCE_ARCHIVE ]]; then
        curl --fail --location --retry 2 --connect-timeout 30 --max-time 300 \
            "https://codeload.github.com/ghostty-org/ghostty/tar.gz/$commit" --output "$GHOSTTY_SOURCE_ARCHIVE.download"
        mv "$GHOSTTY_SOURCE_ARCHIVE.download" "$GHOSTTY_SOURCE_ARCHIVE"
    fi
    printf '%s  %s\n' "$checksum" "$GHOSTTY_SOURCE_ARCHIVE" | sha256sum -c -
fi
exec bash scripts/check-native-platform.sh "$stage" "$target"
