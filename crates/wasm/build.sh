#!/usr/bin/env bash
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd -- "$here/../.." && pwd)
source "$repo/scripts/native-build-env.sh"
te_native_build_env "$repo"
if (( $# > 1 )) || [[ $# == 1 && $1 != --host && $1 != --iroh ]]; then
  echo 'Usage: crates/wasm/build.sh [--host | --iroh]' >&2
  exit 2
fi
# Install with: cargo install wasm-bindgen-cli --version 0.2.130 --locked --root target/wasm-bindgen-0.2.130
bind() {
  "$repo/target/wasm-bindgen-0.2.130/bin/wasm-bindgen" --target web --remove-name-section --out-dir "$here/example/$1" --out-name "$2" \
    "$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/terminal_engine_wasm.wasm"
}
(
te_native_rustflags "$repo" wasm32-unknown-unknown
module=(cargo build --locked --release --target wasm32-unknown-unknown --manifest-path "$here/Cargo.toml" "${TE_NATIVE_CARGO_FLAGS[@]}")
"${module[@]}"
bind pkg terminal_engine_wasm
# The WebGPU module is separate, so that other browser clients never download it.
"${module[@]}" --features webgpu
bind pkg-webgpu terminal_engine_webgpu
)
# A host build must resolve its own target-specific flag source.
te_native_rustflags "$repo"
if [[ ${1:-} == --iroh ]]; then
  cargo build --locked --release --manifest-path "$here/host/Cargo.toml" --features bundled-assets,iroh --bins "${TE_NATIVE_CARGO_FLAGS[@]}"
elif [[ ${1:-} == --host ]]; then
  cargo build --locked --release --manifest-path "$here/host/Cargo.toml" --features bundled-assets --bin terminal-engine-browser-host "${TE_NATIVE_CARGO_FLAGS[@]}"
fi
