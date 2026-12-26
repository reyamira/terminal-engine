#!/usr/bin/env bash
# Shared environment of the native, SDK and browser builds. Source this file, call
# te_native_build_env ROOT and te_native_rustflags ROOT [TARGET], then pass
# "${TE_NATIVE_CARGO_FLAGS[@]}" to Cargo. Released files then contain no local paths.
te_native_build_env() {
    local root=$1 sources=$1/target/sources
    # Keep package path remapping out of the normal Cargo build.
    export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$root/target/packaging}
    [[ $CARGO_TARGET_DIR == /* ]] || export CARGO_TARGET_DIR=$PWD/$CARGO_TARGET_DIR
    export ZIG_GLOBAL_CACHE_DIR=${ZIG_GLOBAL_CACHE_DIR:-$root/target/zig-global-cache}
    [[ $ZIG_GLOBAL_CACHE_DIR == /* ]] || export ZIG_GLOBAL_CACHE_DIR=$PWD/$ZIG_GLOBAL_CACHE_DIR
    if [[ -n ${TE_ZIG_BUILD_CACHE:-} ]]; then
        export ZIG="$root/scripts/cache-zig.sh"
    fi
    # Use the pinned native inputs of this checkout, if they exist.
    if [[ -z ${GHOSTTY_SOURCE_DIR:-} && -f $sources/ghostty.tar.gz ]]; then
        export GHOSTTY_SOURCE_ARCHIVE=${GHOSTTY_SOURCE_ARCHIVE:-$sources/ghostty.tar.gz}
    fi
    if [[ -d $sources/deps ]]; then
        export GHOSTTY_ZIG_SYSTEM_DIR=${GHOSTTY_ZIG_SYSTEM_DIR:-$sources/deps}
    fi
}

te_native_rustflags() {
    local root=$1 target=${2:-} separator=$'\x1f' variable map quoted config='build.rustflags=['
    local flags=() remaps=()
    [[ -n $target ]] || target=$(rustc -vV | sed -n 's/^host: //p')
    te_native_path_maps "$root"
    remaps=("${TE_NATIVE_PATH_MAPS[@]/#/--remap-path-prefix=}")
    te_native_cflags "$target"
    TE_NATIVE_CARGO_FLAGS=()
    # Cargo reads flags from one source only, in this order. Extend the source that the caller selected.
    variable=CARGO_TARGET_$(printf '%s' "$target" | tr '[:lower:]-' '[:upper:]_')_RUSTFLAGS
    if [[ -n ${CARGO_ENCODED_RUSTFLAGS+set} ]]; then
        IFS=$separator read -r -a flags <<< "$CARGO_ENCODED_RUSTFLAGS"
    elif [[ -n ${RUSTFLAGS+set} ]]; then
        read -r -a flags <<< "$RUSTFLAGS"
    elif [[ -n ${!variable+set} ]]; then
        read -r -a flags <<< "${!variable}"
    else
        # A command-line array extends build.rustflags from the Cargo configuration.
        for map in "${remaps[@]}"; do
            quoted=${map//\\/\\\\}
            config+="\"${quoted//\"/\\\"}\","
        done
        # Used by the calling scripts; shell arrays cannot be exported.
        # shellcheck disable=SC2034
        TE_NATIVE_CARGO_FLAGS=(--config "$config]")
        return
    fi
    flags+=("${remaps[@]}")
    CARGO_ENCODED_RUSTFLAGS=$(IFS=$separator; printf '%s' "${flags[*]}")
    export CARGO_ENCODED_RUSTFLAGS
}

# Replace each local directory in compiled files with a fixed name.
te_native_path_maps() {
    local root=$1 sysroot commit
    sysroot=$(rustc --print sysroot)
    commit=$(rustc -vV | sed -n 's/^commit-hash: //p')
    # Broad roots come first: the compiler uses the last matching prefix.
    TE_NATIVE_PATH_MAPS=(
        "$HOME=/build-home"
        "${TMPDIR:-/tmp}=/build-tmp"
        "$root=/terminal-engine"
        "${CARGO_HOME:-$HOME/.cargo}=/cargo"
        "$CARGO_TARGET_DIR=/target"
        "$sysroot=/rust-toolchain"
        "$sysroot/lib/rustlib/src/rust=/rustc/$commit"
        "$ZIG_GLOBAL_CACHE_DIR=/zig-cache"
    )
    [[ -z ${GHOSTTY_SOURCE_DIR:-} ]] || TE_NATIVE_PATH_MAPS+=("$GHOSTTY_SOURCE_DIR=/ghostty-source")
    [[ -z ${GHOSTTY_ZIG_SYSTEM_DIR:-} ]] || TE_NATIVE_PATH_MAPS+=("$GHOSTTY_ZIG_SYSTEM_DIR=/ghostty-deps")
}

# Apply the same names to C code. terminal-engine-vt-sys reads the first two variables.
te_native_cflags() {
    local target=${1//-/_} variable flags=("${TE_NATIVE_PATH_MAPS[@]/#/-ffile-prefix-map=}") escaped
    local zig_flags=("${flags[@]}")
    if [[ -n ${TE_ZIG_BUILD_CACHE:-} ]]; then
        # Release products have distinct temporary roots. Ghostty compiles in
        # stable cache paths, so its flags must not contain those product roots.
        zig_flags=(
            -ffile-prefix-map=/cache=/build-cache
            -ffile-prefix-map=/tmp=/build-tmp
            -ffile-prefix-map=/work=/terminal-engine
            -ffile-prefix-map=/opt=/build-tools
            -ffile-prefix-map=/opt/rustup=/rust-toolchain
            -ffile-prefix-map=/opt/zig=/zig-toolchain
        )
    fi
    export TE_PRIVATE_BUILD=1 TE_NATIVE_CFLAGS
    TE_NATIVE_CFLAGS=$(IFS=$'\x1f'; printf '%s' "${zig_flags[*]}")
    # cc-rs reads shell-escaped flags, and prefers target-specific variables.
    export CC_SHELL_ESCAPED_FLAGS=1
    printf -v escaped ' %q' "${flags[@]}"
    for variable in {,HOST_,TARGET_}{CFLAGS,CXXFLAGS} {CFLAGS,CXXFLAGS}_"$target"; do
        [[ $variable == CFLAGS || $variable == CXXFLAGS || -n ${!variable+set} ]] || continue
        export "$variable=${!variable-}$escaped"
    done
}
