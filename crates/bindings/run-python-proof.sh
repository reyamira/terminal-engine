#!/usr/bin/env bash
set -euo pipefail
binding_root="$(cd -P "$(dirname "$0")" && pwd)"
exec "$binding_root/run-language-proof.sh" python "$@"
