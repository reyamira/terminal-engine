#!/usr/bin/env bash
# Native execution only: the host compiler, library, C consumer and wheel must agree.
set -euo pipefail
root=$(cd -P "$(dirname "$0")/.." && pwd)
cd "$root"
if (($# != 1)); then
    echo 'Usage: bash scripts/check-native-platform.sh OUTPUT_DIRECTORY' >&2
    exit 2
fi
stage_name=setup
stage_started=$SECONDS
total_started=$SECONDS
stage() {
    printf 'TIMING: native platform / %s: %ss\n' "$stage_name" "$((SECONDS - stage_started))" >&2
    stage_name=$1
    stage_started=$SECONDS
}
report_timing() {
    status=$?
    printf 'TIMING: native platform / %s: %ss (exit %s)\n' "$stage_name" "$((SECONDS - stage_started))" "$status" >&2
    printf 'TIMING: native platform / total: %ss\n' "$((SECONDS - total_started))" >&2
}
trap report_timing EXIT
mkdir -p "$1"
out=$(cd "$1" && pwd -P)
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$root/target/native-sdk-platform}
[[ $CARGO_TARGET_DIR == /* ]] || export CARGO_TARGET_DIR=$root/$CARGO_TARGET_DIR
source "$root/scripts/native-build-env.sh"
te_native_build_env "$root"
export PYTHON=${PYTHON:-python3}
export PYTHONDONTWRITEBYTECODE=1
unset PYTHONOPTIMIZE LD_LIBRARY_PATH LD_PRELOAD DYLD_LIBRARY_PATH DYLD_FALLBACK_LIBRARY_PATH DYLD_INSERT_LIBRARIES
host=$(rustc -vV | sed -n 's/^host: //p')
case $host in
    x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu|x86_64-unknown-linux-musl|x86_64-apple-darwin|aarch64-apple-darwin) ;;
    *) echo 'Unsupported native SDK validation host.' >&2; exit 2 ;;
esac
case $(uname -s) in
    Linux) library=libterminal_engine_interop.so.1; rpath="-Wl,-rpath,\$ORIGIN/../lib" ;;
    Darwin) library=libterminal_engine_interop.dylib; rpath='-Wl,-rpath,@loader_path/../lib' ;;
esac
# Both the library and the wheel's license inventory use the independent C manifest.
stage 'locked dependency fetch'
cargo fetch --locked --manifest-path crates/c/Cargo.toml --target "$host"
mkdir -p "$out/lib" "$out/bin" "$out/src" "$out/include"
stage 'C ABI layout and native library build'
"${CC:-cc}" -std=c11 -Icrates/c -fsyntax-only crates/c/abi-contract.c
bash crates/c/build-library.sh release directory "$out/lib/$library"
stage 'runtime requirements and schema'
"$PYTHON" scripts/report-native-runtime.py "$out/lib/$library" "$out/runtime.json"
"$PYTHON" -I crates/c/schema.py dump "$out/lib/$library" "$out/schema.json" --features directory
"$PYTHON" -I crates/c/schema.py check "$out/lib/$library" "$out/schema.json"
stage 'C consumer compilation'
# Compile copied sources, not checkout-relative includes.
cp crates/c/terminal-engine-interop.h "$out/include/"
cp crates/c/{scenario.c,scenario.h,sdk-proof.c} scripts/native-platform-proof.c "$out/src/"
compile() {
    "${CC:-cc}" -std=c11 -Wall -Wextra -Werror -O2 -pthread -I"$out/include" \
        "$@" "$out/lib/$library" "$rpath"
}
compile "$out/src/native-platform-proof.c" "$out/src/scenario.c" -o "$out/bin/direct-proof"
compile "$out/src/sdk-proof.c" -o "$out/bin/sdk-proof"
# The common proof supplies its own event deadlines; no sleeps or GPU are involved.
stage 'C consumer execution'
(cd "$out" && ./bin/direct-proof && ./bin/sdk-proof --directory)
stage 'installed Python wheel'
bash crates/bindings/package-python.sh --directory --library "$out/lib/$library" --out-dir "$out/python"
printf '%s\n' 'PASS: native C ABI layouts, local C PTY, extended SDK, and installed Python wheel.'
printf '%s\n' 'Not covered: other language SDKs on this target, remote/device transport execution, older operating systems, or GPU hardware.'
