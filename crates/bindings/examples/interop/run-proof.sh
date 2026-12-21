#!/usr/bin/env bash
set -euo pipefail
here="$(cd -P "$(dirname "$0")" && pwd)"
root="$(cd "$here/../../../.." && pwd)"
if [[ "${1:-}" == --help ]]; then
    cat <<'HELP'
Usage: bash crates/bindings/examples/interop/run-proof.sh [--reuse | --run-client LIBRARY]
Build and run the experimental C reference consumer on Linux.
--reuse skips the adapter release build and reuses its shared library.
--run-client tests the compiled client against another library without relinking.
Requires Rust, a C compiler, /bin/sh, and stty.
CC overrides the compiler command.
CARGO_TARGET_DIR defaults to target/graphics. Generated outputs use its interop/.
This experiment does not define a supported production C ABI.
HELP
    exit 0
fi
if [[ $# == 2 && $1 == --run-client ]]; then
    client="${CARGO_TARGET_DIR:-$root/target/graphics}/interop/bin/c-proof"
    probe=$(mktemp -d)
    trap 'rm -rf "$probe"' EXIT
    install -m755 "$2" "$probe/libterminal_engine_interop.so"
    LD_LIBRARY_PATH="$probe" "$client"
    exit 0
fi
[[ $# == 0 || ( $# == 1 && "$1" == --reuse ) ]] || { echo 'Unknown option' >&2; exit 2; }
[[ "$(uname -s)" == Linux ]] || { echo 'This reference runner currently supports Linux.' >&2; exit 2; }
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target/graphics}"
[[ "$CARGO_TARGET_DIR" == /* ]] || export CARGO_TARGET_DIR="$PWD/$CARGO_TARGET_DIR"
export GHOSTTY_SOURCE_ARCHIVE="${GHOSTTY_SOURCE_ARCHIVE:-$root/target/sources/ghostty.tar.gz}"
export GHOSTTY_ZIG_SYSTEM_DIR="${GHOSTTY_ZIG_SYSTEM_DIR:-$root/target/sources/deps}"
out="$CARGO_TARGET_DIR/interop"
mkdir -p "$out"/{include,lib,bin}
if [[ "${1:-}" != --reuse ]]; then
    cargo build --manifest-path "$here/Cargo.toml" --release --offline
fi
install -m644 "$here/terminal-engine-interop.h" "$out/include/"
install -m755 "$CARGO_TARGET_DIR/release/libterminal_engine_interop.so" "$out/lib/"
# Keep the checkout header out of the compiler's quoted-include search path.
consumer=$(mktemp -d)
trap 'rm -rf "$consumer"' EXIT
cp "$here"/{c-proof.c,scenario.c,scenario.h} "$consumer/"
"${CC:-cc}" -std=c11 -Wall -Wextra -Werror -O2 -I "$out/include" \
    "$consumer/c-proof.c" "$consumer/scenario.c" -L "$out/lib" -lterminal_engine_interop \
    '-Wl,-rpath,$ORIGIN/../lib' -o "$out/bin/c-proof"
env -u LD_LIBRARY_PATH "$out/bin/c-proof"
