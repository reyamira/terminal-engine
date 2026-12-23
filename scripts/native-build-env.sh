#!/usr/bin/env bash
# Source this file, initialize the environment, then pass TE_NATIVE_CARGO_FLAGS to Cargo.
te_native_build_env() {
    local root=$1 source_dir=${TE_NATIVE_SOURCE_DIR:-$1/target/sources}
    export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$root/target/graphics}
    [[ $CARGO_TARGET_DIR == /* ]] || export CARGO_TARGET_DIR=$PWD/$CARGO_TARGET_DIR
    # The verified CI installation replaces local source discovery, not explicit overrides.
    if [[ -n ${TE_CI_VT:-} ]]; then return; fi
    export ZIG_GLOBAL_CACHE_DIR=${ZIG_GLOBAL_CACHE_DIR:-$root/target/zig-global-cache}
    [[ $ZIG_GLOBAL_CACHE_DIR == /* ]] || export ZIG_GLOBAL_CACHE_DIR=$PWD/$ZIG_GLOBAL_CACHE_DIR
    if [[ -z ${GHOSTTY_SOURCE_DIR:-} && -f $source_dir/ghostty.tar.gz ]]; then
        export GHOSTTY_SOURCE_ARCHIVE=${GHOSTTY_SOURCE_ARCHIVE:-$source_dir/ghostty.tar.gz}
    fi
    if [[ -d $source_dir/deps ]]; then
        export GHOSTTY_ZIG_SYSTEM_DIR=${GHOSTTY_ZIG_SYSTEM_DIR:-$source_dir/deps}
    fi
}

# Keep this policy in the packaged crate so producer and importer identities agree.
source "$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)/crates/native/libghostty-vt-sys/native/compiler-paths.sh"

# Use the same compiler policy from Python and Node build entry points.
if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
    set -euo pipefail
    mode=$1 root=$2
    shift 2
    te_native_build_env "$root"
    case $mode in
        --cargo)
            te_native_rustflags "$root" "${TE_BUILD_TARGET:-}"
            exec "$@" "${TE_NATIVE_CARGO_FLAGS[@]}"
            ;;
        --cc)
            # C and C++ read no Rust files. Keep the shared policy without requiring a Rust toolchain.
            rustc() { echo /no-rust-toolchain; }
            te_native_cflags "$root"
            # The compiler can be several words, such as zig c++, so its options come last.
            exec "$@" "${TE_NATIVE_C_FLAGS[@]}"
            ;;
        *) echo 'Expected --cargo or --cc.' >&2; exit 2 ;;
    esac
fi

# Keep stdout available for commands that return paths or Cargo JSON.
te_native_timed() (
    local label=$1 started=$SECONDS result=0
    shift
    "$@" || result=$?
    printf 'DURATION %s: %ss (exit %s)\n' "$label" "$((SECONDS - started))" "$result" >&2
    exit "$result"
)
