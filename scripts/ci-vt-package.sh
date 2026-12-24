#!/usr/bin/env bash
# Build the pinned Linux VT installation and write its public archive with all notices to GIHON_OUTPUT.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
rm -rf -- target/ci-vt
CARGO_TARGET_DIR=target/ci-vt-build LIBGHOSTTY_VT_SYS_OPTIMIZE=ReleaseFast python3 -B scripts/ci-vt.py build
python3 -B scripts/ci-vt.py verify
tar -czf "${GIHON_OUTPUT:?}" LICENSE-APACHE LICENSE-MIT \
    crates/native/libghostty-vt-sys/{LICENSE,LICENSE-APACHE,UPSTREAM,licenses} crates/bindings/licenses \
    -C target ci-vt
