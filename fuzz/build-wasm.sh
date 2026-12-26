#!/usr/bin/env bash
# Build only the public replay package used by wasm-smoke.mjs.
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd -- "$here/.." && pwd)
export GHOSTTY_SOURCE_ARCHIVE=${GHOSTTY_SOURCE_ARCHIVE:-$repo/target/sources/ghostty.tar.gz}
export GHOSTTY_ZIG_SYSTEM_DIR=${GHOSTTY_ZIG_SYSTEM_DIR:-$repo/target/sources/deps}

build_wasm() {
  cargo build --locked --release --target wasm32-unknown-unknown --manifest-path "$repo/crates/wasm/Cargo.toml"
  "${WASM_BINDGEN:-$repo/target/wasm-bindgen-0.2.130/bin/wasm-bindgen}" --target web \
    --out-dir "$here/wasm-pkg" --out-name terminal_engine_wasm \
    "$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/terminal_engine_wasm.wasm"
  # Mark the generated .js module as ESM without changing another workspace.
  printf '%s\n' '{"type":"module"}' > "$here/wasm-pkg/package.json"
}

source "$repo/scripts/verification-workspace.sh"
te_verify_run "$repo" fuzz-wasm build_wasm
