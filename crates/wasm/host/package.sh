#!/usr/bin/env bash
# Build the browser host and Iroh binaries and write their archive to DIR. Print its path.
set -euo pipefail
[[ $# == 1 ]] || { echo 'Usage: crates/wasm/host/package.sh DIR' >&2; exit 2; }
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd -- "$here/../../.." && pwd)
mkdir -p -- "$1"
output=$(cd -- "$1" && pwd)
target=x86_64-unknown-linux-gnu
[[ $(rustc -vV | sed -n 's/^host: //p') == "$target" ]] || { echo "Browser host packages require $target." >&2; exit 1; }

# The binaries embed the base module.
module=$repo/crates/wasm/example/pkg/terminal_engine_wasm
if [[ ! -f $module.js || ! -f ${module}_bg.wasm ]]; then
  bash "$repo/crates/wasm/build.sh" --base >&2
fi
source "$repo/scripts/native-build-env.sh"
te_native_build_env "$repo"
te_native_rustflags "$repo" "$target"
cargo build --locked --release --manifest-path "$here/Cargo.toml" \
  --features bundled-assets,iroh --bins "${TE_NATIVE_CARGO_FLAGS[@]}" >&2

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$here/Cargo.toml")
name=terminal-engine-browser-host-$version-$target
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
bundle=$stage/$name
mkdir -p "$bundle/bin"
{
  echo "Target: $target"
  rustc --version
  for binary in terminal-engine-browser-host terminal-engine-browser-iroh; do
    install -m 755 "$CARGO_TARGET_DIR/release/$binary" "$bundle/bin/$binary"
    printf '\n%s\n' "$binary"
    readelf -hW "$bundle/bin/$binary" | grep -E 'Class:|Machine:'
    readelf -dW "$bundle/bin/$binary" | grep -F '(NEEDED)'
    printf 'Highest referenced glibc: %s\n' \
      "$(readelf -VW "$bundle/bin/$binary" | grep -oE 'GLIBC_[0-9.]+' | sort -Vu | tail -n 1 | cut -d_ -f2)"
  done
} > "$bundle/PLATFORM.txt"
python3 -B "$repo/crates/wasm/notices.py" host "$bundle"

archive=$output/$name.tar.gz
tar --sort=name --mtime="@${SOURCE_DATE_EPOCH:-0}" --mode=u+rwX,go+rX,go-w --owner=0 --group=0 --numeric-owner \
  -C "$stage" -cf - "$name" | gzip -n > "$archive"
printf '%s\n' "$archive"
