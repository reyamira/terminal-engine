#!/usr/bin/env bash
# Build the shared C library for the SDK archive and for local Python bindings.
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
if (( $# != 3 )) || [[ $1 != debug && $1 != release ]]; then
    echo 'Usage: build-library.sh debug|release FEATURES DESTINATION' >&2
    exit 2
fi
profile=$1 features=$2 destination=$3
target=x86_64-unknown-linux-gnu
[[ $(rustc -vV | sed -n 's/^host: //p') == "$target" ]] || { echo "The native SDK requires a $target host." >&2; exit 2; }
# A target triple would move the artifact out of the profile directory.
unset CARGO_BUILD_TARGET
source "$root/scripts/native-build-env.sh"
te_native_build_env "$root"
flags=(--manifest-path "$here/Cargo.toml" --locked --features "$features")
# Owner threads can outlive dlclose, so the loader must keep this library mapped.
link_flags=("-Wl,-z,nodelete")
if [[ $profile == release ]]; then
    te_native_rustflags "$root"
    flags+=(--release "${TE_NATIVE_CARGO_FLAGS[@]}")
    link_flags+=("-Wl,--strip-debug")
fi
cargo build "${flags[@]}" >&2
"${CC:-cc}" -shared "${link_flags[@]}" -Wl,-soname,libterminal_engine_interop.so.1,-z,defs,--gc-sections \
    -Wl,--version-script="$here/exports.map",--no-undefined-version \
    -Wl,--whole-archive "$CARGO_TARGET_DIR/$profile/libterminal_engine_interop.a" -Wl,--no-whole-archive \
    -lm -ldl -lpthread -lrt -lutil -o "$destination"
