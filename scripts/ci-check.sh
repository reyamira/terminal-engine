#!/usr/bin/env bash
# Run one check of the CI graph. Install the VT build that Gihon supplies, if the check depends on it.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
if [[ -n ${GIHON_DEP_vt:-} ]]; then
    rm -rf -- target/ci-vt
    mkdir -p target
    tar -xzf "$GIHON_DEP_vt" -C target ci-vt
    # Check the inputs, headers and static library before use.
    python3 -B scripts/ci-vt.py verify
    hash=$(sha256sum target/ci-vt/manifest.json)
    export TE_CI_VT=$PWD/target/ci-vt TE_CI_VT_MANIFEST_SHA256=${hash%% *} LIBGHOSTTY_VT_SYS_OPTIMIZE=ReleaseFast
fi
exec "$@"
