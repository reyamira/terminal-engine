#!/usr/bin/env bash
# Build the Node packages on their own target, then run installed consumers there.
# Bash 3.2 on macOS must be able to run this script.
set -euo pipefail
root=$(cd -P "$(dirname "$0")/.." && pwd)
cd "$root"
# Both are multi-platform indexes. The consumer image has no compiler, Rust or Zig.
build_image=rust:1.96-alpine3.23@sha256:14b9b5f47dcc6644d0f0c1b35a2c2c5d0124f67159aaee28a348627523459b55
consumer_image=node:22-alpine@sha256:83d923b3c7447fd998cbada9d918d67f64efc7375a104f4ce681f0e8cd496400
usage() {
    cat >&2 <<'HELP'
Usage: bash scripts/check-node-platform.sh RUST_TARGET EMPTY_ABSOLUTE_OUTPUT
Build, package and check @terminal-engine/node. RUST_TARGET must match this machine.
Requires Zig and network access. GNU Linux and macOS also require Rust, Node.js with
its headers, npm, Python 3.11+ and a C++17 compiler. musl requires Docker instead:
one Alpine container builds, and a second one without build tools runs the consumers.
  OUTPUT/sdk   the native SDK prefix
  OUTPUT/node  the packages: bundled/*.tgz and npm/*.tgz
Build state stays in target/node-platform/RUST_TARGET.
HELP
    exit 2
}
inside=false
if [[ ${1:-} == --inside ]]; then inside=true; shift; fi
[[ $# == 2 && $2 == /* && -d $2 ]] || usage
target=$1
output=$(cd -P "$2" && pwd)
case $target:$(uname -s):$(uname -m) in
    x86_64-unknown-linux-*:Linux:x86_64|aarch64-unknown-linux-*:Linux:aarch64|\
    x86_64-apple-darwin:Darwin:x86_64|aarch64-apple-darwin:Darwin:arm64) ;;
    *) echo "$target needs a native host, not $(uname -sm)." >&2; exit 2 ;;
esac
case $output/ in "$root/"*) echo 'The output directory must be outside the checkout.' >&2; exit 2 ;; esac
[[ -z $(ls -A "$output") ]] || { echo 'The output directory must be empty.' >&2; exit 2; }
state=$root/target/node-platform/$target

if [[ $target == *-linux-musl && $inside == false ]]; then
    zig=$(command -v zig) || { echo 'Install the official Zig build first.' >&2; exit 2; }
    zig=$(dirname "$(readlink -f "$zig")")
    mkdir -p "$state"
    docker run --rm --init -v "$root:/work:ro" -v "$state:/work/target/node-platform/$target" \
        -v "$output:/output" -v "$zig:/opt/zig:ro" -w /work -e "OWNER=$(id -u):$(id -g)" \
        -e CARGO_BUILD_JOBS -e CARGO_INCREMENTAL -e CARGO_PROFILE_RELEASE_OPT_LEVEL -e LIBGHOSTTY_VT_SYS_OPTIMIZE \
        "$build_image" sh -ec '
            apk add --no-cache bash build-base linux-headers binutils curl git ncurses nodejs nodejs-dev npm python3 su-exec
            export PATH=$PATH:/opt/zig
            # The build runs as the checkout owner, so its files stay writable and Git trusts the source.
            exec su-exec "$OWNER" bash scripts/check-node-platform.sh --inside "$@"
        ' sh "$target" /output
    # Only this image build uses the network. It adds Vim for the application check.
    consumer=$(printf 'FROM %s\nRUN apk add --no-cache vim\n' "$consumer_image" | docker build -q -)
    exec docker run --rm --init --network none --user "$(id -u):$(id -g)" -e HOME=/tmp \
        -v "$root:/work:ro" -v "$output:/output:ro" -w /work "$consumer" sh -ec '
            command -v vim
            for tool in cc c++ gcc g++ clang make cargo rustc zig; do
                if command -v "$tool"; then echo "The consumer image must not contain $tool." >&2; exit 1; fi
            done
            exec node crates/bindings/typescript/check-package.mjs /output/node
        '
fi
if [[ $inside == true ]]; then
    export HOME=$state/home CARGO_HOME=$state/cargo-home npm_config_cache=$state/npm
    # Alpine Rust links musl statically by default. Procedural macros and the SDK need the shared one.
    export RUSTFLAGS='-C target-feature=-crt-static -C relocation-model=pic'
    mkdir -p "$HOME"
fi
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$state/cargo}
[[ $CARGO_TARGET_DIR == /* ]] || export CARGO_TARGET_DIR=$root/$CARGO_TARGET_DIR
export ZIG_GLOBAL_CACHE_DIR=${ZIG_GLOBAL_CACHE_DIR:-$state/zig}
mkdir "$output/sdk" "$output/node"
cargo fetch --locked --manifest-path crates/c/Cargo.toml --target "$target"
bash crates/c/build-target.sh "$target" "$output/sdk"
bash crates/bindings/typescript/package.sh "$output/sdk" "$output/node"
if [[ $inside == false ]]; then
    node crates/bindings/typescript/check-package.mjs "$output/node"
fi
