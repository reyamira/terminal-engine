#!/usr/bin/env bash
set -euo pipefail
if (( $# != 0 )); then
    echo 'Usage: scripts/verify-release.sh' >&2
    exit 2
fi
root=$(cd -P "$(dirname "$0")/.." && pwd)
cd "$root"
source "$root/scripts/verification-workspace.sh"
te_verify_run "$root" release cargo publish --locked --dry-run --workspace --exclude terminal-engine-bindings
