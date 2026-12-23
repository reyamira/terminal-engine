#!/usr/bin/env bash
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd -- "$here/../.." && pwd)
source "$repo/scripts/native-build-env.sh"
te_native_build_env "$repo"
variant=all
host=
output=
while (( $# )); do
  case $1 in
    --base|--webgpu)
      [[ $variant == all && -z $host ]] || { echo 'Select one WASM variant.' >&2; exit 2; }
      variant=${1#--}
      shift
      ;;
    --host|--iroh)
      [[ $variant == all && -z $host ]] || { echo 'Select one build mode.' >&2; exit 2; }
      host=$1
      shift
      ;;
    --output)
      [[ $# -ge 2 && -z $output ]] || { echo '--output requires one directory.' >&2; exit 2; }
      output=$2
      shift 2
      ;;
    *)
      echo 'Usage: crates/wasm/build.sh [--base | --webgpu | --host | --iroh] [--output DIR]' >&2
      exit 2
      ;;
  esac
done
if [[ -n $output && $variant == all ]]; then
  echo '--output requires --base or --webgpu.' >&2
  exit 2
fi
# Install with: cargo install wasm-bindgen-cli --version 0.2.130 --locked --root target/wasm-bindgen-0.2.130
bindgen=$repo/target/wasm-bindgen-0.2.130/bin/wasm-bindgen
# Only staged producers select a tool from their isolated Gihon environment.
if [[ -n $output ]]; then
  bindgen=${WASM_BINDGEN:-$bindgen}
fi
bind() {
  "$bindgen" --target web --remove-name-section --out-dir "${output:-$here/example/$1}" --out-name "$2" \
    "$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/terminal_engine_wasm.wasm"
}
(
te_native_rustflags "$repo" wasm32-unknown-unknown
module=(cargo build --locked --release --target wasm32-unknown-unknown --manifest-path "$here/Cargo.toml" "${TE_NATIVE_CARGO_FLAGS[@]}")
if [[ $variant != webgpu ]]; then
  "${module[@]}"
  bind pkg terminal_engine_wasm
fi
# The WebGPU module is separate, so that other browser clients never download it.
if [[ $variant != base ]]; then
  "${module[@]}" --features webgpu
  bind pkg-webgpu terminal_engine_webgpu
fi
)
# A host build must resolve its own target-specific flag source.
te_native_rustflags "$repo"
if [[ $host == --iroh ]]; then
  cargo build --locked --release --manifest-path "$here/host/Cargo.toml" --features bundled-assets,iroh --bins "${TE_NATIVE_CARGO_FLAGS[@]}"
elif [[ $host == --host ]]; then
  cargo build --locked --release --manifest-path "$here/host/Cargo.toml" --features bundled-assets --bin terminal-engine-browser-host "${TE_NATIVE_CARGO_FLAGS[@]}"
fi
