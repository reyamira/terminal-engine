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
    python3 -B scripts/local_native_gihon.py prepare "$output/private"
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
export CARGO_INCREMENTAL=0 CARGO_PROFILE_RELEASE_OPT_LEVEL=0 LIBGHOSTTY_VT_SYS_OPTIMIZE=ReleaseFast
export CARGO_TARGET_DIR=/cache/cargo ZIG_GLOBAL_CACHE_DIR=/cache/zig
jobs=$(nproc)
jobs=$((jobs / 2))
((jobs >= 1)) || jobs=1
((jobs <= 8)) || jobs=8
export CARGO_BUILD_JOBS=${TE_LOCAL_JOBS:-$jobs}
[[ $CARGO_BUILD_JOBS =~ ^[1-9][0-9]*$ ]] || { echo 'TE_LOCAL_JOBS must be a positive integer.' >&2; exit 2; }
export TE_SDK_REQUIRE_BASELINES=1 TE_SDK_BASELINE_BOOTSTRAP=0 TE_SDK_STRESS=1 TE_SDK_PROFILE=1
export TE_SDK_BASELINE_FIRST=$output/private/trusted/first/baseline.tar.gz
export TE_SDK_BASELINE_LATEST=$output/private/trusted/latest/baseline.tar.gz
export TE_SDK_SAVE_BASELINE=$output/private/baseline.tar.gz
unset TE_SDK_BASELINE TE_CI_KOTLIN_SINGLE TE_CI_SWIFT_ONONE TE_SDK_COMPAT_BUILD LD_PRELOAD LD_LIBRARY_PATH
source scripts/native-build-env.sh
te_native_build_env "$root"
te_native_rustflags "$root"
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

"$PYTHON" -B scripts/local_native_gihon.py run "$output/private" 2>&1 | tee "$output/private/gate.log"

work=$(mktemp -d /tmp/terminal-engine-native.XXXXXXXX)
trap 'rm -rf -- "$work"' EXIT
version=$("$PYTHON" -c 'import tomllib; print(tomllib.load(open("crates/c/Cargo.toml", "rb"))["package"]["version"])')
name=$("$PYTHON" -B -c 'import sys; sys.path.insert(0, "scripts"); from native_package import sdk_archive_name; print(sdk_archive_name(sys.argv[1]))' "$version")
archive=$CARGO_TARGET_DIR/packages/$name
mkdir "$work/sdk"
tar -xzf "$archive" --strip-components=1 -C "$work/sdk"
"$PYTHON" scripts/report-native-runtime.py "$work/sdk/lib/libterminal_engine_interop.so.1" "$work/runtime.json"

{
    te_native_timed 'decoder Rust properties' cargo test --manifest-path crates/c/Cargo.toml --lib --release --locked --offline --features directory "${TE_NATIVE_CARGO_FLAGS[@]}" sdk::properties
    te_native_timed 'decoder C properties' bash crates/c/decoder/run.sh --library "$work/sdk/lib/libterminal_engine_interop.so.1" --seed 0x54454445434f4445 --rounds 32 --report "$output/private/decoder-report.json"
    te_native_timed 'decoder instrumented C properties' bash crates/c/decoder/run.sh --library "$work/sdk/lib/libterminal_engine_interop.so.1" --seed 0x54454445434f4445 --rounds 32 --sanitize --report "$output/private/decoder-sanitized-report.json"
} 2>&1 | tee "$output/private/decoder.log"

# Export from the saved clients' exact packages. Nothing rebuilds during export or sealing.
"$PYTHON" -I scripts/native-sdk-baseline.py export-sdk "$archive" "$work/sdk" "$work/native" "$(git rev-parse HEAD)" --baseline "$TE_SDK_SAVE_BASELINE"
cp "$work/runtime.json" "$work/native/runtime.json"
"$PYTHON" -B scripts/release.py seal-native "$work/native"
# The mount remains empty until every required native stage has passed.
for file in "$work/native"/*; do
    cp "$file" "$output/native/"
done
