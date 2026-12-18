#!/usr/bin/env bash
set -euo pipefail

if [[ $# -lt 1 || $# -gt 2 || ! ${2:-all} =~ ^(all|--api-only|--features-only)$ ]]; then
  echo 'Usage: bash scripts/check-release.sh PREVIOUS_REGISTRY_VERSION [--api-only|--features-only]' >&2
  exit 2
fi
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
python3 scripts/release_versions.py -- "$1"
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$PWD/target/graphics"}
if [[ ${DOCS_RS+x} ]]; then
  echo "Unset DOCS_RS: only the isolated API builder may skip native linking." >&2
  exit 2
fi

if [[ ${2:-all} != --features-only ]]; then
  python3 scripts/check-api.py "$1"
fi
if [[ ${2:-all} != --api-only ]]; then
  # Run on a Linux native-offscreen host with pinned Ghostty inputs.
  cargo hack check --locked --release --lib --each-feature \
    -p terminal-engine -p terminal-engine-operations -p terminal-engine-remote
fi
