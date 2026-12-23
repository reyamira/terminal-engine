#!/usr/bin/env bash
# Run one package producer for Gihon. A new output directory follows the given command.
# The producer's only archive becomes the Gihon product. Gihon removes everything beside it.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
work=${GIHON_OUTPUT:?Gihon sets this output path}.work
mkdir -p "$work/home" "$work/packages"
export HOME=$work/home LC_ALL=C PYTHONDONTWRITEBYTECODE=1
"$@" "$work/packages" >&2
archives=("$work/packages"/*.tar.gz)
[[ ${#archives[@]} == 1 && -f ${archives[0]} ]] || { echo 'Expected exactly one package archive.' >&2; exit 1; }
mv -- "${archives[0]}" "$GIHON_OUTPUT"
