#!/usr/bin/env bash
# Compiler privacy policy shared by release builds and the packaged VT producer.
te_native_path_maps() {
    local root=$1 sysroot rust_commit
    sysroot=$(rustc --print sysroot)
    rust_commit=$(rustc -vV | sed -n 's/^commit-hash: //p')
    # Broad roots come first: the compiler uses the last matching prefix.
    TE_NATIVE_PATH_MAPS=()
    [[ -z ${HOME:-} ]] || TE_NATIVE_PATH_MAPS+=("$HOME=/build-home")
    TE_NATIVE_PATH_MAPS+=(
        "${TMPDIR:-/tmp}=/build-tmp"
        "$root=/terminal-engine"
        "${CARGO_HOME:-$HOME/.cargo}=/cargo"
        "${CARGO_TARGET_DIR:-$root/target/graphics}=/target"
        "$sysroot=/rust-toolchain"
        "$sysroot/lib/rustlib/src/rust=/rustc/$rust_commit"
    )
    [[ -z ${ZIG_GLOBAL_CACHE_DIR:-} ]] || TE_NATIVE_PATH_MAPS+=("$ZIG_GLOBAL_CACHE_DIR=/zig-cache")
    [[ -z ${GHOSTTY_SOURCE_DIR:-} ]] || TE_NATIVE_PATH_MAPS+=("$GHOSTTY_SOURCE_DIR=/ghostty-source")
    [[ -z ${GHOSTTY_ZIG_SYSTEM_DIR:-} ]] || TE_NATIVE_PATH_MAPS+=("$GHOSTTY_ZIG_SYSTEM_DIR=/ghostty-deps")
    [[ -z ${TERMINAL_ENGINE_SDK_PREFIX:-} ]] || TE_NATIVE_PATH_MAPS+=("$TERMINAL_ENGINE_SDK_PREFIX=/native-sdk")
    [[ -z ${NODE_INCLUDE_DIR:-} ]] || TE_NATIVE_PATH_MAPS+=("$NODE_INCLUDE_DIR=/node-headers")
    return 0
}

te_native_rustflags() {
    local root=$1 target=${2:-${CARGO_BUILD_TARGET:-}} separator=$'\x1f' encoded remap quoted
    local config='build.rustflags=[' target_variable
    local caller_flags=() remaps=()
    [[ -n $target ]] || target=$(rustc -vV | sed -n 's/^host: //p')
    te_native_cflags "$root"
    for remap in "${TE_NATIVE_PATH_MAPS[@]}"; do
        remaps+=("--remap-path-prefix=$remap")
    done
    export TE_PRIVATE_BUILD=1
    export TE_NATIVE_CFLAGS
    TE_NATIVE_CFLAGS=$(IFS=$separator; printf '%s' "${TE_NATIVE_C_FLAGS[*]}")
    te_native_export_cflags "$target"
    TE_NATIVE_CARGO_FLAGS=()
    if [[ -n ${TE_NATIVE_BUILD_EPOCH+set} ]]; then
        [[ $TE_NATIVE_BUILD_EPOCH =~ ^[0-9]+$ ]] || { echo 'TE_NATIVE_BUILD_EPOCH must be a nonnegative integer.' >&2; return 2; }
        TE_NATIVE_CARGO_FLAGS+=(--config "env.SOURCE_DATE_EPOCH.value=\"$TE_NATIVE_BUILD_EPOCH\"" --config env.SOURCE_DATE_EPOCH.force=true)
    fi
    # A target environment setting takes precedence over build.rustflags too.
    if [[ -n $target ]]; then
        target_variable=CARGO_TARGET_$(printf '%s' "$target" | tr '[:lower:]-' '[:upper:]_')_RUSTFLAGS
        if [[ -n ${!target_variable+set} && -z ${CARGO_ENCODED_RUSTFLAGS+set} && -z ${RUSTFLAGS+set} ]]; then
            read -r -a caller_flags <<< "${!target_variable}"
            encoded=$(IFS=$separator; printf '%s' "${caller_flags[*]-}")
            for remap in "${remaps[@]}"; do encoded+=${encoded:+$separator}$remap; done
            export CARGO_ENCODED_RUSTFLAGS=$encoded
            return
        fi
    fi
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
        TE_NATIVE_CARGO_FLAGS+=(--config "${config}]")
    fi
}

te_native_cflags() {
    local root=$1 mapping
    te_native_path_maps "$root"
    TE_NATIVE_C_FLAGS=()
    for mapping in "${TE_NATIVE_PATH_MAPS[@]}"; do
        TE_NATIVE_C_FLAGS+=("-ffile-prefix-map=$mapping")
    done
}

# cc-rs honors shell-escaped flags and target-specific environment overrides.
te_native_export_cflags() {
    local target=${1//-/_} variable flag escaped value
    local variables=(CFLAGS CXXFLAGS HOST_CFLAGS HOST_CXXFLAGS TARGET_CFLAGS TARGET_CXXFLAGS)
    variables+=("CFLAGS_$target" "CXXFLAGS_$target")
    for variable in "${variables[@]}"; do
        [[ $variable == CFLAGS || $variable == CXXFLAGS || -n ${!variable+set} ]] || continue
        value=${!variable-}
        for flag in "${TE_NATIVE_C_FLAGS[@]}"; do
            printf -v escaped '%q' "$flag"
            case " $value " in
                *" $escaped "*) ;;
                *) value+=${value:+ }$escaped ;;
            esac
        done
        export "$variable=$value"
    done
    export CC_SHELL_ESCAPED_FLAGS=1
}

if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
    set -euo pipefail
    [[ $1 == --cargo ]] || { echo 'Expected --cargo.' >&2; exit 2; }
    root=$2
    shift 2
    te_native_rustflags "$root" "${TE_BUILD_TARGET:-}"
    exec "$@" "${TE_NATIVE_CARGO_FLAGS[@]}"
fi
