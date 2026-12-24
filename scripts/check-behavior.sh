#!/usr/bin/env bash
# Public behavior commands use the same Gihon graph as CI and local releases.
set -euo pipefail

requested=${1:-}
[[ $requested != all ]] || requested=core,remote,bindings,operations
if [[ $# != 1 || ! $requested =~ ^(core|remote|bindings|operations)(,(core|remote|bindings|operations))*$ ]]; then
    echo 'Usage: bash scripts/check-behavior.sh all|GROUP[,GROUP...] (core, remote, bindings, operations)' >&2
    exit 2
fi
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
exec python3 -B scripts/ci.py local "$requested"
