#!/usr/bin/env bash
# Public GPU commands use the same Gihon graph as CI.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
exec python3 -B scripts/gpu_products.py "$@"
