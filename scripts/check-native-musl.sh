#!/usr/bin/env bash
# Run real musl C and Python processes, never a glibc-hosted cross compile.
set -euo pipefail
root=$(cd -P "$(dirname "$0")/.." && pwd)
cd "$root"
if [[ ${1:-} != --inside ]]; then
    (($# == 0)) || { echo 'Usage: bash scripts/check-native-musl.sh' >&2; exit 2; }
    [[ $(uname -s):$(uname -m) == Linux:x86_64 ]] || { echo 'This musl check requires a Linux x86_64 Docker host.' >&2; exit 2; }
    mkdir -p target/native-sdk-musl
    exec docker run --rm --init --cpus=2 --memory=6g --memory-swap=6g \
        -e CARGO_BUILD_JOBS=2 -e CARGO_INCREMENTAL=0 -e CARGO_PROFILE_RELEASE_OPT_LEVEL=0 \
        -v "$root:/work:ro" -v "$root/target/native-sdk-musl:/work/target/native-sdk-musl" \
        -w /work rust:1.96-alpine3.23@sha256:addffc00fc29651ab600b411be00775753252125b017a92513f76ca12c0b9624 sh -ec '
            apk add --no-cache bash build-base linux-headers binutils curl xz python3 py3-pip py3-virtualenv ca-certificates vim
            exec bash scripts/check-native-musl.sh --inside
        '
fi
(($# == 1)) || exit 2
export CARGO_TARGET_DIR=$root/target/native-sdk-musl/cargo
export RUSTFLAGS='-C target-feature=-crt-static -C relocation-model=pic'
# Alpine Python cannot install build requirements into its managed system environment.
python3 -m venv "$root/target/native-sdk-musl/python-tools"
export PYTHON=$root/target/native-sdk-musl/python-tools/bin/python
"$PYTHON" -m pip install build==1.2.2.post1 packaging==25.0 setuptools==80.9.0 wheel==0.45.1
# The native build checks the pinned source archive itself. Verify the Zig tool too.
version=$(sed -n 's/^pub const ZIG_VERSION: &str = "\([^"]*\)";.*/\1/p' crates/native/libghostty-vt-sys/native/inputs.rs)
zig=$root/target/native-sdk-musl/zig-$version
if [[ ! -x $zig/zig ]]; then
    mkdir -p "$zig"
    "$PYTHON" - "$version" "$zig" <<'PY'
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import urllib.request
version, output = sys.argv[1:]
with urllib.request.urlopen('https://ziglang.org/download/index.json', timeout=60) as response:
    release = json.load(response)[version]['x86_64-linux']
archive = Path(output) / 'zig.tar.xz'
with urllib.request.urlopen(release['tarball'], timeout=60) as response, archive.open('wb') as target:
    import shutil
    shutil.copyfileobj(response, target)
if hashlib.file_digest(archive.open('rb'), 'sha256').hexdigest() != release['shasum']:
    raise SystemExit('Zig archive checksum mismatch')
subprocess.run(['tar', '-xJf', str(archive), '--strip-components=1', '-C', output], check=True)
archive.unlink()
PY
fi
export PATH=$zig:$PATH
[[ $(zig version) == "$version" ]] || { echo 'Unexpected Zig compiler version.' >&2; exit 1; }
# Keep compiled musl outputs separate from host-native build caches.
unset GHOSTTY_SOURCE_DIR GHOSTTY_SOURCE_ARCHIVE GHOSTTY_ZIG_SYSTEM_DIR
bash scripts/check-native-platform.sh "$root/target/native-sdk-musl/result"
