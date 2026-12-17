#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 1 || ! $1 =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo 'Usage: bash scripts/check-release.sh PREVIOUS_REGISTRY_VERSION' >&2
  exit 2
fi
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$PWD/target/graphics"}
baseline=$1
native_features=(--features kitty-graphics --features osc-context --features offscreen)

# A pre-1.0 minor bump permits breaking changes. Unlike the semver gate, this
# report still lists additions, removals and changed signatures for review.
cargo public-api --version
report_dir="$CARGO_TARGET_DIR/api-diff/$baseline"
mkdir -p "$report_dir"
for package in terminal-engine terminal-engine-remote terminal-engine-operations \
    terminal-engine-glyphon terminal-engine-render-interop terminal-engine-vt terminal-engine-vt-sys; do
  features=(--all-features)
  case "$package" in
    terminal-engine-vt|terminal-engine-vt-sys)
      features=(--no-default-features "${native_features[@]}") ;;
  esac
  printf '\nPublic API changes: %s since %s\n' "$package" "$baseline"
  cargo +nightly public-api -p "$package" --color never --omit blanket-impls "${features[@]}" diff "$baseline" \
    | tee "$report_dir/$package.txt"
done

# Run on a Linux native-offscreen build host with the pinned Ghostty inputs.
cargo hack check --locked --release --lib --each-feature -p terminal-engine -p terminal-engine-operations -p terminal-engine-remote
cargo semver-checks --workspace --exclude terminal-engine-bindings \
  --exclude terminal-engine-vt --exclude terminal-engine-vt-sys \
  --all-features --baseline-version "$baseline"
# Offscreen owns its native library and cannot use link-dynamic or pkg-config.
cargo semver-checks -p terminal-engine-vt -p terminal-engine-vt-sys \
  --only-explicit-features "${native_features[@]}" \
  --baseline-version "$baseline"
