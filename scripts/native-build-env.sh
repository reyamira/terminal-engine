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

te_native_rustflags() {
    local root=$1 separator=$'\x1f' encoded remap quoted config='build.rustflags=['
    local caller_flags=() remaps=(
        "--remap-path-prefix=$root=/terminal-engine"
        "--remap-path-prefix=$CARGO_TARGET_DIR=/target"
        "--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
        "--remap-path-prefix=$(rustc --print sysroot)/lib/rustlib/src/rust=/rustc/$(rustc -vV | sed -n 's/^commit-hash: //p')"
    )
    TE_NATIVE_CARGO_FLAGS=()
    # Cargo reads flags from one source only. Preserve the caller's selected source.
    if [[ -n ${CARGO_ENCODED_RUSTFLAGS+set} || -n ${RUSTFLAGS+set} ]]; then
        if [[ -n ${CARGO_ENCODED_RUSTFLAGS+set} ]]; then
            encoded=$CARGO_ENCODED_RUSTFLAGS
        else
            read -r -a caller_flags <<< "$RUSTFLAGS"
            encoded=$(IFS=$separator; printf '%s' "${caller_flags[*]-}")
        fi
        for remap in "${remaps[@]}"; do
            case "$separator$encoded$separator" in
                *"$separator$remap$separator"*) ;;
                *) encoded+=${encoded:+$separator}$remap ;;
            esac
        done
        export CARGO_ENCODED_RUSTFLAGS=$encoded
    else
        # Command-line arrays extend build.rustflags from Cargo configuration.
        for remap in "${remaps[@]}"; do
            quoted=${remap//\\/\\\\}
            quoted=${quoted//\"/\\\"}
            config+="\"$quoted\","
        done
        # Used by the calling build scripts; shell arrays cannot be exported.
        # shellcheck disable=SC2034
        TE_NATIVE_CARGO_FLAGS=(--config "${config}]")
    fi
}

# Keep stdout available for commands that return paths or Cargo JSON.
te_native_timed() (
    local label=$1 started=$SECONDS result=0
    shift
    "$@" || result=$?
    printf 'DURATION %s: %ss (exit %s)\n' "$label" "$((SECONDS - started))" "$result" >&2
    exit "$result"
)
