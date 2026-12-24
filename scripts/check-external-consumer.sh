#!/usr/bin/env bash
# Run the independent consumer through the repository's shared Gihon graph.
set -euo pipefail
exec python3 -B "$(dirname -- "${BASH_SOURCE[0]}")/tool_products.py" consumer "$@"
