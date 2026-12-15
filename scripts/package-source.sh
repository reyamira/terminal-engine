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
for package in . crates/native/libghostty-vt-sys crates/native/libghostty-vt crates/native/render-interop crates/vendor/glyphon crates/bindings crates/operations; do
  files=$(cargo package --manifest-path "$package/Cargo.toml" --list --allow-dirty --offline)
  while IFS= read -r file; do
    # Cargo lists generated registry metadata too. Keep the original workspace manifests.
    [[ -f $package/$file ]] || continue
    mkdir -p -- "$bundle/$package/$(dirname -- "$file")"
    cp -- "$package/$file" "$bundle/$package/$file"
  done <<< "$files"
done
cp Cargo.lock "$bundle/Cargo.lock"
cp -R scripts docs "$bundle/"
if [[ $native == true ]]; then
  : "${GHOSTTY_SOURCE_ARCHIVE:?Set GHOSTTY_SOURCE_ARCHIVE to the pinned source archive}"
  : "${GHOSTTY_ZIG_SYSTEM_DIR:?Set GHOSTTY_ZIG_SYSTEM_DIR to the Zig package store}"
  [[ -f $GHOSTTY_SOURCE_ARCHIVE && -d $GHOSTTY_ZIG_SYSTEM_DIR ]] || { printf 'Native inputs do not exist.\n' >&2; exit 1; }
  expected=$(sed -n 's/^const ARCHIVE_SHA256: &str = "\([^"]*\)";.*/\1/p' crates/native/libghostty-vt-sys/native/source.rs)
  actual=$(sha256sum "$GHOSTTY_SOURCE_ARCHIVE")
  [[ ${actual%% *} == "$expected" ]] || { printf 'Ghostty source archive checksum mismatch.\n' >&2; exit 1; }
  mkdir -p "$bundle/native-inputs"
  cp "$GHOSTTY_SOURCE_ARCHIVE" "$bundle/native-inputs/ghostty.tar.gz"
  # Preserve complete source trees and notices, not only compiled native objects.
  cp -R "$GHOSTTY_ZIG_SYSTEM_DIR" "$bundle/native-inputs/deps"
  "${ZIG:-zig}" version > "$bundle/native-inputs/zig-version.txt"
fi
tar --sort=name --mtime="@${SOURCE_DATE_EPOCH:-0}" --mode=u+rwX,go+rX,go-w --owner=0 --group=0 --numeric-owner -C "$stage" -cf - terminal-engine | gzip -n > "$output"
sha256sum "$output"
