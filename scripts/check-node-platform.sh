#!/usr/bin/env bash
# Run one stage of the installed Node package check on its own target. scripts/native_platforms.py declares the stages,
# and Gihon starts this script in the private input tree of a product. GIHON_DEP_NAME holds the output of another stage.
#   sdk       the native SDK prefix
#   packages  the packages (archives.tar) and their staged directory with its TypeScript compiler (stage.tar)
#   consumer  installed consumers of the exact packages
# musl targets run in Alpine: one image builds, and another one without build tools runs the consumers.
# `build-tools` and `consumer-tools` print the tool identities of these images.
# Bash 3.2 on macOS must be able to run this script.
set -euo pipefail
root=$(cd -P "$(dirname "$0")/.." && pwd)
cd "$root"
# Both are multi-platform indexes. The consumer image has no compiler, Rust or Zig.
build_image=rust:1.96-alpine3.23@sha256:14b9b5f47dcc6644d0f0c1b35a2c2c5d0124f67159aaee28a348627523459b55
consumer_image=node:22-alpine@sha256:83d923b3c7447fd998cbada9d918d67f64efc7375a104f4ce681f0e8cd496400
inside=false
if [[ ${1:-} == --inside ]]; then inside=true; shift; fi
stage=${1:-} target=${2:-}
if (($# != 2)) || [[ $stage != *-tools && -z ${GIHON_OUTPUT:-} ]]; then
    echo 'Gihon runs this producer. Use: python3 scripts/native_platforms.py check node [--musl] --output NEW_DIRECTORY' >&2
    exit 2
fi
case $target:$(uname -s):$(uname -m) in
    x86_64-unknown-linux-gnu:Linux:x86_64) host=linux_x64 ;;
    aarch64-unknown-linux-gnu:Linux:aarch64) host=linux_arm64 ;;
    x86_64-unknown-linux-musl:Linux:x86_64) host=musl_x64 ;;
    aarch64-unknown-linux-musl:Linux:aarch64) host=musl_arm64 ;;
    x86_64-apple-darwin:Darwin:x86_64) host=macos_x64 ;;
    aarch64-apple-darwin:Darwin:arm64) host=macos_arm64 ;;
    *) echo "$target needs a native host, not $(uname -sm)." >&2; exit 2 ;;
esac
dependency() {
    local name=GIHON_DEP_node_${host}_$1
    printf '%s\n' "${!name:?}"
}
# The input tree is temporary. Compiler caches stay below the checkout.
state=${TE_PLATFORM_STATE:-${TE_NATIVE_CHECKOUT:-$root}/target/native-platform/node-$target}
work=$(mktemp -d)
finish() {
    status=$?
    rm -rf -- "$work"
    printf 'TIMING: node %s / %s: %ss (exit %s)\n' "$target" "$stage" "$SECONDS" "$status" >&2
}
if [[ $stage == *-tools ]]; then trap 'rm -rf -- "$work"' EXIT; else trap finish EXIT; fi
unpack_packages() {
    mkdir "$work/node"
    tar -xf "$(dependency packages)/archives.tar" -C "$work/node"
    mkdir "$work/node/package"
    tar -xf "$(dependency packages)/stage.tar" -C "$work/node/package"
}

if [[ $target == *-linux-musl && $inside == false ]]; then
    source scripts/alpine-container.sh
    case $stage in
        consumer|consumer-tools)
            # The application check needs Vim. Only this image build uses the network.
            image=$(te_alpine_image "$consumer_image" 'apk add --timeout 30 --no-cache vim') ;;
        *)
            image=$(te_alpine_image "$build_image" 'apk add --timeout 30 --no-cache bash build-base linux-headers binutils curl git ncurses nodejs nodejs-dev npm python3') ;;
    esac
    case $stage in
        *-tools) te_alpine_tools "$image" ;;
        consumer)
            unpack_packages
            docker run --rm --init --network none --user "$(id -u):$(id -g)" -e HOME=/tmp \
                -v "$root:/work:ro" -v "$work/node:/output:ro" -w /work "$image" sh -ec '
                    command -v vim
                    for tool in cc c++ gcc g++ clang make cargo rustc zig; do
                        if command -v "$tool"; then echo "The consumer image must not contain $tool." >&2; exit 1; fi
                    done
                    exec node crates/bindings/typescript/check-package.mjs /output
                ' ;;
        *)
            OPTIONS=(-e CARGO_BUILD_JOBS -e CARGO_INCREMENTAL -e CARGO_PROFILE_RELEASE_OPT_LEVEL
                -e LIBGHOSTTY_VT_SYS_CPU -e LIBGHOSTTY_VT_SYS_OPTIMIZE
                -e CARGO_HOME=/state/cargo-home -e npm_config_cache=/state/npm)
            if [[ $stage == sdk ]]; then
                zig=$(python3 -B scripts/install_zig.py --static)
                OPTIONS+=(-v "$(dirname "$zig"):/opt/zig:ro")
            fi
            te_alpine_run "$image" "$root" "$state" bash scripts/check-node-platform.sh --inside "$stage" "$target" ;;
    esac
    exit
fi
if [[ $inside == true ]]; then
    export PATH=/opt/zig:$PATH
    # Alpine Rust links musl statically by default. Procedural macros and the SDK need the shared one.
    export RUSTFLAGS='-C target-feature=-crt-static -C relocation-model=pic'
fi
export CARGO_TARGET_DIR=$state/cargo ZIG_GLOBAL_CACHE_DIR=$state/zig
export PYTHON=python3 PYTHONDONTWRITEBYTECODE=1 # Gihon records the identity of this interpreter.
# Only pinned downloads and the checked GHOSTTY_SOURCE_ARCHIVE can supply native sources.
unset GHOSTTY_SOURCE_DIR GHOSTTY_ZIG_SYSTEM_DIR TE_NATIVE_SOURCE_DIR TE_CI_VT TE_CI_VT_MANIFEST_SHA256 TE_NODE_DEPENDENCIES
# Keep links and executable bits in one file.
pack() {
    python3 -B -c '
import pathlib, sys
sys.path.insert(0, "scripts")
from native_compile import pack
pack(*map(pathlib.Path, sys.argv[1:]))
' "$1" "$2"
}

case $stage in
    sdk)
        mkdir "$work/sdk"
        cargo fetch --locked --manifest-path crates/c/Cargo.toml --target "$target"
        options=()
        if [[ $target != *-linux-musl ]]; then
            # The native check of this host declares the same library. Alpine images differ between the checks.
            name=GIHON_DEP_native_${host}_library
            case $target in
                *-darwin) options=(--library "${!name:?}/libterminal_engine_interop.dylib") ;;
                *) options=(--library "${!name:?}/libterminal_engine_interop.so.1") ;;
            esac
        fi
        bash crates/c/build-target.sh "$target" "$work/sdk" ${options[@]+"${options[@]}"}
        pack "$work/sdk" "$GIHON_OUTPUT"
        ;;
    packages)
        mkdir "$work/sdk" "$work/node" "$work/archives"
        tar -xf "$(dependency sdk)" -C "$work/sdk"
        bash crates/bindings/typescript/package.sh "$work/sdk" "$work/node"
        pack "$work/node/package" "$GIHON_OUTPUT/stage.tar"
        mv "$work/node/bundled" "$work/node/npm" "$work/archives/"
        pack "$work/archives" "$GIHON_OUTPUT/archives.tar"
        ;;
    consumer)
        unpack_packages
        node crates/bindings/typescript/check-package.mjs "$work/node"
        ;;
    *) echo "Unknown stage: $stage" >&2; exit 2 ;;
esac
