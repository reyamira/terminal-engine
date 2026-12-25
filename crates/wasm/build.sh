#!/usr/bin/env bash
# Build the browser modules into example/, and optionally a native browser host.
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd -- "$here/../.." && pwd)
source "$repo/scripts/native-build-env.sh"
te_native_build_env "$repo"
mode=${1:-}
case $mode in
  ''|--base|--webgpu|--host|--iroh) ;;
  *) mode=invalid ;;
esac
if [[ $mode == invalid || $# -gt 1 ]]; then
  echo 'Usage: crates/wasm/build.sh [--base | --webgpu | --host | --iroh]' >&2
  exit 2
fi

bindgen=${WASM_BINDGEN:-$(command -v wasm-bindgen || true)}
bindgen=${bindgen:-$repo/target/wasm-bindgen-0.2.130/bin/wasm-bindgen}
found=$("$bindgen" --version 2>/dev/null | head -n 1 || true)
if [[ $found != 'wasm-bindgen 0.2.130' ]]; then
  echo "wasm-bindgen 0.2.130 is required; $bindgen reports: ${found:-not runnable}" >&2
  echo 'Run: cargo install wasm-bindgen-cli --version 0.2.130 --locked --root target/wasm-bindgen-0.2.130' >&2
  echo 'If another version is on PATH, set WASM_BINDGEN to the installed program.' >&2
  exit 1
fi
bind() {
  "$bindgen" --target web --remove-name-section --out-dir "$here/example/$1" --out-name "$2" \
    "$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/terminal_engine_wasm.wasm"
}
(
te_native_rustflags "$repo" wasm32-unknown-unknown
module=(cargo build --locked --release --target wasm32-unknown-unknown --manifest-path "$here/Cargo.toml" "${TE_NATIVE_CARGO_FLAGS[@]}")
if [[ $mode != --webgpu ]]; then
  "${module[@]}"
  bind pkg terminal_engine_wasm
fi
# The WebGPU module is separate, so that other browser clients never download it.
if [[ $mode != --base ]]; then
  "${module[@]}" --features webgpu
  bind pkg-webgpu terminal_engine_webgpu
fi
)
# A host build must resolve its own target-specific flag source.
te_native_rustflags "$repo"
if [[ $mode == --iroh ]]; then
  cargo build --locked --release --manifest-path "$here/host/Cargo.toml" --features bundled-assets,iroh --bins "${TE_NATIVE_CARGO_FLAGS[@]}"
elif [[ $mode == --host ]]; then
  cargo build --locked --release --manifest-path "$here/host/Cargo.toml" --features bundled-assets --bin terminal-engine-browser-host "${TE_NATIVE_CARGO_FLAGS[@]}"
fi
