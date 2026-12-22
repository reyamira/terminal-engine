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
    mkdir -p target/native-sdk-musl/cache
    stage 'Alpine container'
    docker run --rm --init --cpus=2 --memory=6g --memory-swap=6g \
        -e CARGO_BUILD_JOBS=2 -e CARGO_INCREMENTAL=0 -e CARGO_PROFILE_RELEASE_OPT_LEVEL=0 \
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
# Recheck the cached archive against official metadata before extracting the tool.
stage 'verified Zig compiler'
version=$(sed -n 's/^pub const ZIG_VERSION: &str = "\([^"]*\)";.*/\1/p' crates/native/libghostty-vt-sys/native/inputs.rs)
zig=$root/target/native-sdk-musl/zig-$version
downloads=$root/target/native-sdk-musl/cache/downloads
mkdir -p "$downloads"
"$PYTHON" - "$version" "$zig" "$downloads" <<'PY'
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import urllib.request

version, output, downloads = sys.argv[1:]
with urllib.request.urlopen('https://ziglang.org/download/index.json', timeout=60) as response:
    release = json.load(response)[version]['x86_64-linux']
archive = Path(downloads) / f'zig-{version}-x86_64-linux.tar.xz'
if not archive.exists():
    temporary = archive.with_suffix('.download')
    with urllib.request.urlopen(release['tarball'], timeout=60) as response, temporary.open('wb') as target:
        shutil.copyfileobj(response, target)
    temporary.replace(archive)
with archive.open('rb') as source:
    if hashlib.file_digest(source, 'sha256').hexdigest() != release['shasum']:
        raise SystemExit('Zig archive checksum mismatch')
# Never execute an unverified compiler restored separately from its archive.
if Path(output).exists():
    shutil.rmtree(output)
Path(output).mkdir()
subprocess.run(['tar', '-xJf', str(archive), '--strip-components=1', '-C', output], check=True)
PY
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
