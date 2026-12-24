#!/usr/bin/env bash
# Build and seal the exact tested native packages inside the pinned Ubuntu tool image.
set -euo pipefail
umask 077
root=$(cd -P "$(dirname "$0")/.." && pwd)
cd "$root"

if [[ ${1:-} != --container ]]; then
    [[ $# == 1 && $1 == /* ]] || { echo 'Usage: bash scripts/local-native.sh ABS_TEMP_ROOT' >&2; exit 2; }
    output=$1
    [[ -d $output && ! -L $output ]] || { echo 'Native output root must be an existing real directory.' >&2; exit 2; }
    for directory in native private source; do
        [[ ! -e $output/$directory ]] || { echo "Refusing to replace native staging: $output/$directory" >&2; exit 2; }
    done
    [[ -z $(git status --porcelain --untracked-files=all) ]] || { echo 'Native release requires a clean source checkout.' >&2; exit 2; }
    mkdir "$output/native" "$output/private"
    python3 -B scripts/local_native_inputs.py "$output/private"
    exec bash scripts/local-native-container.sh "$output"
fi

[[ $# == 2 && $2 == /release ]] || { echo 'Container entrypoint requires /release.' >&2; exit 2; }
# Host builds cannot capture a portable 2.39 baseline. Refuse accidental direct execution.
source /etc/os-release
[[ $ID == ubuntu && $VERSION_ID == 24.04 && $(getconf GNU_LIBC_VERSION) == 'glibc 2.39' && $(uname -m) == x86_64 ]] || {
    echo 'Native release capture requires Ubuntu 24.04 x86_64 with glibc 2.39.' >&2; exit 2;
}
output=$2
[[ -d $output/native && -d $output/private/trusted ]] || { echo 'Missing isolated native release inputs.' >&2; exit 2; }
[[ -z $(find "$output/native" -mindepth 1 -maxdepth 1 -print -quit) ]] || { echo 'Native public output must be empty.' >&2; exit 2; }
[[ -z $(git status --porcelain --untracked-files=all) ]] || { echo 'Container source checkout is not clean.' >&2; exit 2; }
export PYTHON=${PYTHON:-python3} PYTHONDONTWRITEBYTECODE=1
export SOURCE_DATE_EPOCH=$(git show -s --format=%ct HEAD)
# Keep archive timestamps tied to the candidate, but do not rebuild C/C++
# dependencies just because its commit time changed.
export TE_NATIVE_BUILD_EPOCH=315532800
export CARGO_PROFILE_RELEASE_OPT_LEVEL=0 LIBGHOSTTY_VT_SYS_OPTIMIZE=ReleaseFast
export CARGO_TARGET_DIR=/cache/cargo ZIG_GLOBAL_CACHE_DIR=/cache/zig
jobs=$(nproc)
jobs=$((jobs / 2))
((jobs >= 1)) || jobs=1
((jobs <= 8)) || jobs=8
export CARGO_BUILD_JOBS=${TE_LOCAL_JOBS:-$jobs}
[[ $CARGO_BUILD_JOBS =~ ^[1-9][0-9]*$ ]] || { echo 'TE_LOCAL_JOBS must be a positive integer.' >&2; exit 2; }
export TE_SDK_REQUIRE_BASELINES=1 TE_SDK_BASELINE_BOOTSTRAP=0
export TE_SDK_BASELINE_FIRST=$output/private/trusted/first/baseline.tar.gz
export TE_SDK_BASELINE_LATEST=$output/private/trusted/latest/baseline.tar.gz
# The persistent cache keeps the store, so another attempt at this commit repeats only unfinished work.
export TE_SDK_GIHON_STORE=/cache/gihon/store TE_SDK_OUTPUT=$output/private/gate
unset TE_SDK_BASELINE TE_CI_KOTLIN_SINGLE TE_CI_SWIFT_ONONE TE_CI_LLD TE_CI_VT LD_PRELOAD LD_LIBRARY_PATH
# Archived Swift clients can name a different installation of the same runtime.
# Keep discovery separate from loader overrides used only by archived replay.
TE_SDK_SWIFT_RUNTIME_PATH=$("$PYTHON" - <<'PY'
import json
from pathlib import Path
import subprocess
paths = json.loads(subprocess.check_output(["swift", "-print-target-info"]))["paths"]["runtimeLibraryPaths"]
if not any((Path(path) / "libswiftCore.so").is_file() for path in paths):
    raise SystemExit("The installed Swift runtime has no libswiftCore.so")
print(":".join(paths))
PY
)
export TE_SDK_SWIFT_RUNTIME_PATH

bash scripts/check-native-sdks.sh 2>&1 | tee "$output/private/gate.log"

gate=$TE_SDK_OUTPUT
mv "$gate"/baseline.tar.gz{,.sha256} "$gate"/decoder{,-sanitized}-report.json "$output/private/"
mv "$gate/result.json" "$output/private/gate.json"
work=$(mktemp -d /tmp/terminal-engine-native.XXXXXXXX)
trap 'rm -rf -- "$work"' EXIT
version=$("$PYTHON" -c 'import tomllib; print(tomllib.load(open("crates/c/Cargo.toml", "rb"))["package"]["version"])')
name=$("$PYTHON" -B -c 'import sys; sys.path.insert(0, "scripts"); from native_package import sdk_archive_name; print(sdk_archive_name(sys.argv[1]))' "$version")
archive=$gate/packages/$name
mkdir "$work/sdk"
tar -xzf "$archive" --strip-components=1 -C "$work/sdk"

# Export from the saved clients' exact packages. Nothing rebuilds during export or sealing.
"$PYTHON" -I scripts/native-sdk-baseline.py export-sdk "$archive" "$work/sdk" "$work/native" "$(git rev-parse HEAD)" --baseline "$output/private/baseline.tar.gz"
cp "$gate/runtime.json" "$work/native/runtime.json"
rm -r -- "$gate"
"$PYTHON" -B scripts/release.py seal-native "$work/native"
# The public mount remains empty until every required native stage has passed.
for file in "$work/native"/*; do
    cp "$file" "$output/native/"
done
