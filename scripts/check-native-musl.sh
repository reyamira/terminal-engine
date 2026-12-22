#!/usr/bin/env bash
# Run real musl C and Python processes, never a glibc-hosted cross compile.
set -euo pipefail
root=$(cd -P "$(dirname "$0")/.." && pwd)
cd "$root"
stage_name=setup
stage_started=$SECONDS
total_started=$SECONDS
stage() {
    printf 'TIMING: musl / %s: %ss\n' "$stage_name" "$((SECONDS - stage_started))" >&2
    stage_name=$1
    stage_started=$SECONDS
}
report_timing() {
    status=$?
    printf 'TIMING: musl / %s: %ss (exit %s)\n' "$stage_name" "$((SECONDS - stage_started))" "$status" >&2
    printf 'TIMING: musl / total: %ss\n' "$((SECONDS - total_started))" >&2
}
trap report_timing EXIT
if [[ ${1:-} != --inside ]]; then
    (($# == 0)) || { echo 'Usage: bash scripts/check-native-musl.sh' >&2; exit 2; }
    [[ $(uname -s):$(uname -m) == Linux:x86_64 ]] || { echo 'This musl check requires a Linux x86_64 Docker host.' >&2; exit 2; }
    # Allow 3 GB for each worker. The default leaves a shared workstation usable.
    cpus=${TE_MUSL_CPUS:-2}
    [[ $cpus =~ ^[1-9][0-9]*$ ]] || { echo 'TE_MUSL_CPUS must be a positive integer.' >&2; exit 2; }
    memory=$((cpus * 3))g
    mkdir -p target/native-sdk-musl/cache
    stage 'Alpine container'
    docker run --rm --init --cpus="$cpus" --memory="$memory" --memory-swap="$memory" \
        -e CARGO_BUILD_JOBS="$cpus" -e CARGO_INCREMENTAL=0 -e CARGO_PROFILE_RELEASE_OPT_LEVEL=0 \
        -e TE_MUSL_UID="$(id -u)" -e TE_MUSL_GID="$(id -g)" \
        -e HOME=/work/target/native-sdk-musl/cache/home \
        -e CARGO_HOME=/work/target/native-sdk-musl/cache/cargo-home \
        -e ZIG_GLOBAL_CACHE_DIR=/work/target/native-sdk-musl/cache/zig \
        -e PIP_CACHE_DIR=/work/target/native-sdk-musl/cache/pip \
        -v "$root:/work:ro" -v "$root/target/native-sdk-musl:/work/target/native-sdk-musl" \
        -w /work rust:1.96-alpine3.23@sha256:addffc00fc29651ab600b411be00775753252125b017a92513f76ca12c0b9624 sh -ec '
            started=$(date +%s)
            apk add --no-cache bash build-base linux-headers binutils curl xz python3 py3-pip py3-virtualenv ca-certificates vim su-exec
            printf "TIMING: musl / Alpine packages: %ss\n" "$(($(date +%s) - started))" >&2
            # Migrate files from older root-run checks, without changing other targets.
            find /work/target/native-sdk-musl -xdev -user root -exec chown -h "$TE_MUSL_UID:$TE_MUSL_GID" {} +
            # Compile and download as the host user so restored caches stay writable.
            exec su-exec "$TE_MUSL_UID:$TE_MUSL_GID" bash scripts/check-native-musl.sh --inside
        '
    exit
fi
(($# == 1)) || exit 2
export CARGO_TARGET_DIR=$root/target/native-sdk-musl/cargo
export RUSTFLAGS='-C target-feature=-crt-static -C relocation-model=pic'
mkdir -p "$HOME" "$CARGO_HOME" "$ZIG_GLOBAL_CACHE_DIR" "$PIP_CACHE_DIR"
# Alpine Python cannot install build requirements into its managed system environment.
stage 'Python packaging tools'
python3 -m venv "$root/target/native-sdk-musl/python-tools"
export PYTHON=$root/target/native-sdk-musl/python-tools/bin/python
"$PYTHON" -m pip install build==1.2.2.post1 packaging==25.0 setuptools==80.9.0 wheel==0.45.1
# Verify the archive on each run, then extract it again. Never execute a restored compiler.
stage 'verified Zig compiler'
version=$(sed -n 's/^pub const ZIG_VERSION: &str = "\([^"]*\)";.*/\1/p' crates/native/libghostty-vt-sys/native/inputs.rs)
# From https://ziglang.org/download/index.json. Change it together with ZIG_VERSION.
zig_checksum=3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a
zig=$root/target/native-sdk-musl/zig-$version
downloads=$root/target/native-sdk-musl/cache/downloads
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
stage 'verified native source'
commit=$(sed -n 's/^pub const GHOSTTY_COMMIT: &str = "\([^"]*\)";.*/\1/p' crates/native/libghostty-vt-sys/native/inputs.rs)
checksum=$(sed -n 's/^pub const ARCHIVE_SHA256: &str = "\([^"]*\)";.*/\1/p' crates/native/libghostty-vt-sys/native/inputs.rs)
export TE_NATIVE_SOURCE_DIR=$downloads/ghostty-$commit
mkdir -p "$TE_NATIVE_SOURCE_DIR"
archive=$TE_NATIVE_SOURCE_DIR/ghostty.tar.gz
if [[ ! -f $archive ]]; then
    curl --fail --location --retry 2 --connect-timeout 30 --max-time 300 \
        "https://codeload.github.com/ghostty-org/ghostty/tar.gz/$commit" --output "$archive.download"
    mv "$archive.download" "$archive"
fi
printf '%s  %s\n' "$checksum" "$archive" | sha256sum -c -
# Keep compiled musl outputs separate from host-native build caches.
unset GHOSTTY_SOURCE_DIR GHOSTTY_SOURCE_ARCHIVE GHOSTTY_ZIG_SYSTEM_DIR
stage 'native consumers and installed Python wheel'
bash scripts/check-native-platform.sh "$root/target/native-sdk-musl/result"
