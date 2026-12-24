#!/usr/bin/env bash
# Build or recover the host tools through the repository's shared Gihon graph.
set -euo pipefail
exec python3 -B "$(dirname -- "${BASH_SOURCE[0]}")/tool_products.py" tools "$@"
