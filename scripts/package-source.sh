#!/usr/bin/env bash
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
usage() {
  printf '%s\n' 'Usage: scripts/package-source.sh [--native-inputs] [OUTPUT.tar.gz]' \
    'Creates a source workspace with every local dependency and license.' \
    '--native-inputs includes GHOSTTY_SOURCE_ARCHIVE and GHOSTTY_ZIG_SYSTEM_DIR.' \
    'The bundle does not include Rust dependencies, Zig, system libraries or fonts.'
}
native=false
output=$root/target/packages/terminal-engine-source.tar.gz
while (($#)); do
  case "$1" in
    --native-inputs) native=true ;;
    -h|--help) usage; exit 0 ;;
    -*) usage >&2; exit 2 ;;
    *) output=$1 ;;
  esac
  shift
done
mkdir -p -- "$(dirname -- "$output")"
output=$(cd -- "$(dirname -- "$output")" && pwd)/$(basename -- "$output")
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
bundle=$stage/terminal-engine
mkdir -p "$bundle"
cd "$root"
packages=$(cargo metadata --locked --offline --no-deps --format-version 1 | python3 -c '
import json, sys
from pathlib import Path
workspace = json.load(sys.stdin)
for package in workspace["packages"]:
    print(Path(package["manifest_path"]).parent.relative_to(workspace["workspace_root"]))
')
while IFS= read -r package; do
  files=$(cargo package --manifest-path "$package/Cargo.toml" --list --allow-dirty --offline --locked)
  while IFS= read -r file; do
    # Cargo lists generated registry metadata too. Keep the original workspace manifests.
    [[ -f $package/$file ]] || continue
    mkdir -p -- "$bundle/$package/$(dirname -- "$file")"
    cp -- "$package/$file" "$bundle/$package/$file"
  done <<< "$files"
done <<< "$packages"
cp Cargo.lock "$bundle/Cargo.lock"
# A local tool build can leave binaries and absolute host paths under scripts/.
tar --exclude=target --exclude=__pycache__ --exclude='*.pyc' -cf - scripts docs | tar -xf - -C "$bundle"
# The browser library and the native PTY host have independent lockfiles.
mkdir -p "$bundle/crates/wasm/"{example,host}
cp -R crates/wasm/{Cargo.toml,Cargo.lock,package.json,build.sh,src,checks} "$bundle/crates/wasm/"
cp crates/wasm/example/*.{html,js,css,d.ts} "$bundle/crates/wasm/example/"
cp -R crates/wasm/host/{Cargo.toml,Cargo.lock,src} "$bundle/crates/wasm/host/"
# Cargo omits nested workspaces from their parent's package list.
mkdir -p "$bundle/examples/gpu-terminal"
cp -R examples/gpu-terminal/{Cargo.toml,Cargo.lock,src} "$bundle/examples/gpu-terminal/"
mkdir -p "$bundle/crates/node" "$bundle/crates/bindings/examples/interop"
cp -R crates/node/{Cargo.toml,Cargo.lock,build.rs,package.json,package-lock.json,index.cjs,index.d.ts,example.cjs,src,scripts,tests,licenses} "$bundle/crates/node/"
cp crates/node/LICENSE-* "$bundle/crates/node/"
cp crates/bindings/examples/interop/{Cargo.toml,Cargo.lock,*.rs,*.c,*.h,*.sh} "$bundle/crates/bindings/examples/interop/"
cp -R crates/bindings/conformance "$bundle/crates/bindings/"
mkdir -p "$bundle/fuzz"
cp -R fuzz/{Cargo.toml,Cargo.lock,src,fuzz_targets,corpus,*.sh,*.mjs,*.dict} "$bundle/fuzz/"
if [[ $native == true ]]; then
  : "${GHOSTTY_SOURCE_ARCHIVE:?Set GHOSTTY_SOURCE_ARCHIVE to the pinned source archive}"
  : "${GHOSTTY_ZIG_SYSTEM_DIR:?Set GHOSTTY_ZIG_SYSTEM_DIR to the Zig package store}"
  [[ -f $GHOSTTY_SOURCE_ARCHIVE && -d $GHOSTTY_ZIG_SYSTEM_DIR ]] || { printf 'Native inputs do not exist.\n' >&2; exit 1; }
  pins=crates/native/libghostty-vt-sys/native/inputs.rs
  expected=$(sed -n 's/^pub const ARCHIVE_SHA256: &str = "\([^"]*\)";.*/\1/p' "$pins")
  actual=$(sha256sum "$GHOSTTY_SOURCE_ARCHIVE")
  [[ -n $expected && ${actual%% *} == "$expected" ]] || { printf 'Ghostty source archive checksum mismatch.\n' >&2; exit 1; }
  mkdir -p "$bundle/native-inputs"
  cp "$GHOSTTY_SOURCE_ARCHIVE" "$bundle/native-inputs/ghostty.tar.gz"
  # Preserve complete source trees and notices, not only compiled native objects.
  cp -R "$GHOSTTY_ZIG_SYSTEM_DIR" "$bundle/native-inputs/deps"
  expected=$(sed -n 's/^pub const ZIG_VERSION: &str = "\([^"]*\)";.*/\1/p' "$pins")
  [[ $("${ZIG:-zig}" version) == "$expected" ]] || { printf 'Select pinned Zig %s with ZIG.\n' "$expected" >&2; exit 1; }
  printf '%s\n' "$expected" > "$bundle/native-inputs/zig-version.txt"
  cp "$pins" "$bundle/native-inputs/inputs.rs"
fi
tar --sort=name --mtime="@${SOURCE_DATE_EPOCH:-0}" --mode=u+rwX,go+rX,go-w --owner=0 --group=0 --numeric-owner -C "$stage" -cf - terminal-engine | gzip -n > "$output"
sha256sum "$output"
