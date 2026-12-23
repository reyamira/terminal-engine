#!/usr/bin/env bash
# Run one package producer for Gihon, in the private tree of its declared inputs.
# A new output directory follows the given command.
# The producer leaves one package there, and can add checksums and directories.
# That package becomes the Gihon product. Gihon removes everything beside it.
set -euo pipefail
work=${GIHON_OUTPUT:?Gihon sets this output path}.work
mkdir -p "$work/home" "$work/packages"
export HOME=$work/home LC_ALL=C PYTHONDONTWRITEBYTECODE=1
"$@" "$work/packages" >&2
packages=()
for path in "$work/packages"/*; do
    [[ ! -f $path || $path == *.sha256 ]] || packages+=("$path")
done
[[ ${#packages[@]} == 1 ]] || { echo "Expected exactly one package, found ${#packages[@]}." >&2; exit 1; }
mv -- "${packages[0]}" "$GIHON_OUTPUT"
