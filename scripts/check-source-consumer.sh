#!/usr/bin/env bash
# Package the workspace and build an independent pure Rust consumer from the archive.
# Hosted validation and local releases share this check.
set -euo pipefail
(($# == 0)) || { echo 'Usage: bash scripts/check-source-consumer.sh' >&2; exit 2; }
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
cargo fetch --locked
python3 -B scripts/check-licenses.py
bash scripts/package-source.sh
rm -rf -- target/source-check
mkdir -p target/source-check
# Archive times are fixed. Use extraction times so that Cargo cannot reuse a build of older source.
tar -xmzf target/packages/terminal-engine-source.tar.gz -C target/source-check
bash scripts/check-external-consumer.sh --source target/source-check/terminal-engine --features ""
