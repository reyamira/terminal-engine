#!/usr/bin/env bash
set -euo pipefail
cd -P "$(dirname "$0")/../.."
if [[ -z "${GHOSTTY_SOURCE_ARCHIVE:-}" && -f "$PWD/target/sources/ghostty.tar.gz" ]]; then
    export GHOSTTY_SOURCE_ARCHIVE="$PWD/target/sources/ghostty.tar.gz"
fi
if [[ -z "${GHOSTTY_ZIG_SYSTEM_DIR:-}" && -d "$PWD/target/sources/deps" ]]; then
    export GHOSTTY_ZIG_SYSTEM_DIR="$PWD/target/sources/deps"
fi
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target/graphics}"
case "$(uname -s)" in
    Linux) library=libterminal_engine_bindings.so ;;
    Darwin) library=libterminal_engine_bindings.dylib ;;
    *) echo "This proof requires Linux or macOS." >&2; exit 1 ;;
esac
# Keep generated bindings and all generator build artifacts out of source.
generated="$PWD/target/bindings-python"
mkdir -p "$generated"
cargo build -p terminal-engine-bindings --features bindgen
"$CARGO_TARGET_DIR/debug/terminal-engine-bindgen" generate \
    --library "$CARGO_TARGET_DIR/debug/$library" \
    --language python --out-dir "$generated"
ln -sfn "$CARGO_TARGET_DIR/debug/$library" "$generated/$library"
PYTHONPATH="$generated${PYTHONPATH:+:$PYTHONPATH}" python3 crates/bindings/python/proof.py
