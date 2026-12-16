#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 1 || ! $1 =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo 'Usage: bash scripts/check-release.sh PREVIOUS_REGISTRY_VERSION' >&2
  exit 2
fi
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$PWD/target/graphics"}

# Run on a Linux native-offscreen build host with the pinned Ghostty inputs.
# All six public packages share one version. Bindings are source-only.
cargo hack check --locked --release --lib --each-feature -p terminal-engine -p terminal-engine-operations
cargo semver-checks --workspace --exclude terminal-engine-bindings \
  --exclude terminal-engine-vt --exclude terminal-engine-vt-sys \
  --all-features --baseline-version "$1"
# Offscreen owns its native library and cannot use link-dynamic or pkg-config.
cargo semver-checks -p terminal-engine-vt -p terminal-engine-vt-sys \
  --only-explicit-features --features kitty-graphics,osc-context,offscreen \
  --baseline-version "$1"
