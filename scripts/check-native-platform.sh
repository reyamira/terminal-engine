#!/usr/bin/env bash
# Run one stage of the native C and Python check of this host. scripts/native_platforms.py declares the stages, and
# Gihon starts this script in the private input tree of a product. GIHON_DEP_NAME holds the output of another stage.
# Native execution only: the host compiler, library, C consumer and wheel must agree.
# Bash 3.2 on macOS must be able to run this script.
set -euo pipefail
root=$(cd -P "$(dirname "$0")/.." && pwd)
cd "$root"
if (($# != 2)) || [[ -z ${GIHON_OUTPUT:-} ]]; then
    echo 'Gihon runs this producer. Use: python3 scripts/native_platforms.py check native --output NEW_DIRECTORY' >&2
    exit 2
fi
stage=$1 target=$2
case $target:$(uname -s):$(uname -m) in
    x86_64-unknown-linux-gnu:Linux:x86_64) host=linux_x64 ;;
    aarch64-unknown-linux-gnu:Linux:aarch64) host=linux_arm64 ;;
    x86_64-unknown-linux-musl:Linux:x86_64) host=musl_x64 ;;
    x86_64-apple-darwin:Darwin:x86_64) host=macos_x64 ;;
    aarch64-apple-darwin:Darwin:arm64) host=macos_arm64 ;;
    *) echo "$target needs a native host, not $(uname -sm)." >&2; exit 2 ;;
esac
case $host in
    macos_*) library=libterminal_engine_interop.dylib; rpath='-Wl,-rpath,@loader_path/../lib' ;;
    *) library=libterminal_engine_interop.so.1; rpath="-Wl,-rpath,\$ORIGIN/../lib" ;;
esac
work=$(mktemp -d)
finish() {
    status=$?
    rm -rf -- "$work"
    printf 'TIMING: native %s / %s: %ss (exit %s)\n' "$target" "$stage" "$SECONDS" "$status" >&2
}
trap finish EXIT
# The input tree is temporary. Compiler caches stay below the checkout.
state=${TE_PLATFORM_STATE:-${TE_NATIVE_CHECKOUT:?}/target/native-platform/native-$target}
export CARGO_TARGET_DIR=$state/cargo ZIG_GLOBAL_CACHE_DIR=$state/zig
export PYTHON=python3 # Gihon records the identity of this interpreter.
export PYTHONDONTWRITEBYTECODE=1
unset PYTHONOPTIMIZE LD_LIBRARY_PATH LD_PRELOAD DYLD_LIBRARY_PATH DYLD_FALLBACK_LIBRARY_PATH DYLD_INSERT_LIBRARIES
dependency() {
    local name=GIHON_DEP_native_${host}_$1
    printf '%s\n' "${!name:?}"
}
# Both the library and the wheel's license inventory use the independent C manifest.
prepare_rust() {
    [[ $(rustc -vV | sed -n 's/^host: //p') == "$target" ]] || { echo "Rust does not run natively on $target." >&2; exit 2; }
    # Only pinned downloads and the checked GHOSTTY_SOURCE_ARCHIVE can supply native sources.
    unset GHOSTTY_SOURCE_DIR GHOSTTY_ZIG_SYSTEM_DIR TE_NATIVE_SOURCE_DIR TE_CI_VT TE_CI_VT_MANIFEST_SHA256 ZIG
    source "$root/scripts/native-build-env.sh"
    te_native_build_env "$root"
    cargo fetch --locked --manifest-path crates/c/Cargo.toml --target "$target"
}

case $stage in
    library)
        prepare_rust
        bash crates/c/build-library.sh release directory "$GIHON_OUTPUT/$library"
        "$PYTHON" scripts/report-native-runtime.py "$GIHON_OUTPUT/$library" "$GIHON_OUTPUT/runtime.json"
        "$PYTHON" -I crates/c/schema.py dump "$GIHON_OUTPUT/$library" "$GIHON_OUTPUT/schema.json" --features directory
        "$PYTHON" -I crates/c/schema.py check "$GIHON_OUTPUT/$library" "$GIHON_OUTPUT/schema.json"
        ;;
    c)
        mkdir "$work/lib" "$work/bin" "$work/src" "$work/include"
        cp "$(dependency library)/$library" "$work/lib/"
        # Compile copied sources, not checkout-relative includes.
        cp crates/c/terminal-engine-interop.h "$work/include/"
        cp crates/c/{abi-contract.c,scenario.c,scenario.h,sdk-proof.c} scripts/native-platform-proof.c "$work/src/"
        "${CC:-cc}" -std=c11 -I"$work/include" -fsyntax-only "$work/src/abi-contract.c"
        compile() {
            "${CC:-cc}" -std=c11 -Wall -Wextra -Werror -O2 -pthread -I"$work/include" \
                "$@" "$work/lib/$library" "$rpath"
        }
        compile "$work/src/native-platform-proof.c" "$work/src/scenario.c" -o "$work/bin/direct-proof"
        compile "$work/src/sdk-proof.c" -o "$work/bin/sdk-proof"
        # The common proof supplies its own event deadlines; no sleeps or GPU are involved.
        (cd "$work" && ./bin/direct-proof && ./bin/sdk-proof --directory)
        ;;
    wheel)
        prepare_rust
        # The python stage installs and checks this exact wheel.
        bash crates/bindings/package-python.sh --skip-verification --directory --library "$(dependency library)/$library" \
            --out-dir "$work/generated" --wheel-dir "$work/wheels"
        (cd "$work/wheels" && tar -cf "$GIHON_OUTPUT" *.whl *.whl.sha256)
        ;;
    python)
        tar -xf "$(dependency wheel)" -C "$work"
        LC_ALL=C TZ=UTC PYTHONHASHSEED=0 "$PYTHON" crates/bindings/python/verify-wheel.py "$work"/*.whl
        ;;
    agree)
        # The C consumer and the installed wheel must have used the same library.
        tar -xf "$(dependency wheel)" -C "$work"
        "$PYTHON" -I -c '
import pathlib, sys, zipfile
library, wheel = map(pathlib.Path, sys.argv[1:])
with zipfile.ZipFile(wheel) as archive:
    packaged, = (name for name in archive.namelist() if name.endswith((".so", ".dylib")))
    if archive.read(packaged) != library.read_bytes():
        sys.exit("The wheel contains another native library than the C consumer")
' "$(dependency library)/$library" "$work"/*.whl
        printf '%s\n' 'PASS: native C ABI layouts, local C PTY, extended SDK, and installed Python wheel.'
        printf '%s\n' 'Not covered: other language SDKs on this target, remote/device transport execution, older operating systems, or GPU hardware.'
        ;;
    *) echo "Unknown stage: $stage" >&2; exit 2 ;;
esac
