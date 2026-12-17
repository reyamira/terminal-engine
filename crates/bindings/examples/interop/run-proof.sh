#!/usr/bin/env bash
set -euo pipefail
here="$(cd -P "$(dirname "$0")" && pwd)"
root="$(cd "$here/../../../.." && pwd)"
if [[ "${1:-}" == --help ]]; then
    cat <<'HELP'
Usage: bash crates/bindings/examples/interop/run-proof.sh [--reuse]
Build and run experimental C and native Node-API reference consumers on Linux.
--reuse skips the adapter release build and reuses its shared library.
Requires Rust, a C/C++ compiler, Node.js, Node-API headers, /bin/sh, and stty.
NODE_INCLUDE overrides /usr/include/node. CC and CXX override compiler commands.
CARGO_TARGET_DIR defaults to target/graphics. Generated outputs use its interop/.
This experiment does not define a supported production ABI or Node package.
HELP
    exit 0
fi
[[ $# == 0 || ( $# == 1 && "$1" == --reuse ) ]] || { echo 'Unknown option' >&2; exit 2; }
[[ "$(uname -s)" == Linux ]] || { echo 'This reference runner currently supports Linux.' >&2; exit 2; }
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target/graphics}"
[[ "$CARGO_TARGET_DIR" == /* ]] || export CARGO_TARGET_DIR="$PWD/$CARGO_TARGET_DIR"
export GHOSTTY_SOURCE_ARCHIVE="${GHOSTTY_SOURCE_ARCHIVE:-$root/target/sources/ghostty.tar.gz}"
export GHOSTTY_ZIG_SYSTEM_DIR="${GHOSTTY_ZIG_SYSTEM_DIR:-$root/target/sources/deps}"
headers="${NODE_INCLUDE:-/usr/include/node}"
[[ -f "$headers/node_api.h" ]] || { echo 'Set NODE_INCLUDE to installed Node-API headers.' >&2; exit 2; }
out="$CARGO_TARGET_DIR/interop"
mkdir -p "$out"
if [[ "${1:-}" != --reuse ]]; then
    cargo build --manifest-path "$here/Cargo.toml" --release --offline
fi
ln -sfn "$CARGO_TARGET_DIR/release/libterminal_engine_interop.so" "$out/libterminal_engine_interop.so"
"${CC:-cc}" -std=c11 -Wall -Wextra -Werror -fPIC -O2 -I "$here" \
    -c "$here/scenario.c" -o "$out/scenario.o"
"${CC:-cc}" -std=c11 -Wall -Wextra -Werror -O2 -I "$here" \
    "$here/c-proof.c" "$out/scenario.o" -L "$out" -lterminal_engine_interop \
    '-Wl,-rpath,$ORIGIN' -o "$out/c-proof"
"${CXX:-c++}" -std=c++17 -Wall -Wextra -Werror -fPIC -shared -O2 -DNAPI_VERSION=6 \
    -I "$headers" -I "$here" "$here/node-addon.cc" "$out/scenario.o" \
    -L "$out" -lterminal_engine_interop '-Wl,-rpath,$ORIGIN' -o "$out/terminal-engine.node"
"$out/c-proof"
node "$here/node-proof.cjs" "$out/terminal-engine.node"
