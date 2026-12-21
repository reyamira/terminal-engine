#!/usr/bin/env bash
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd -- "$here/../.." && pwd)
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$repo/target/graphics}
if [[ -f "$repo/target/sources/ghostty.tar.gz" ]]; then
  export GHOSTTY_SOURCE_ARCHIVE=${GHOSTTY_SOURCE_ARCHIVE:-$repo/target/sources/ghostty.tar.gz}
fi
if [[ -d "$repo/target/sources/deps" ]]; then
  export GHOSTTY_ZIG_SYSTEM_DIR=${GHOSTTY_ZIG_SYSTEM_DIR:-$repo/target/sources/deps}
fi
if (( $# > 1 )) || [[ $# == 1 && $1 != --host && $1 != --iroh ]]; then
  echo 'Usage: crates/wasm/build.sh [--host | --iroh]' >&2
  exit 2
fi
# Install with: cargo install wasm-bindgen-cli --version 0.2.130 --locked --root target/wasm-bindgen-0.2.130
bind() {
  "$repo/target/wasm-bindgen-0.2.130/bin/wasm-bindgen" --target web --remove-name-section --out-dir "$here/example/$1" --out-name "$2" \
    "$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/terminal_engine_wasm.wasm"
}
module=(cargo build --locked --release --target wasm32-unknown-unknown --manifest-path "$here/Cargo.toml")
"${module[@]}"
bind pkg terminal_engine_wasm
# The WebGPU module is separate, so that other browser clients never download it.
"${module[@]}" --features webgpu
bind pkg-webgpu terminal_engine_webgpu
if [[ ${1:-} == --iroh ]]; then
  cargo build --locked --release --manifest-path "$here/host/Cargo.toml" --features bundled-assets,iroh --bins
elif [[ ${1:-} == --host ]]; then
  cargo build --locked --release --manifest-path "$here/host/Cargo.toml" --features bundled-assets --bin terminal-engine-browser-host
fi
