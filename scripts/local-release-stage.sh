#!/usr/bin/env bash
# Build one stage of the local release for Gihon: local-release-stage.sh STAGE DIRECTORY...
# scripts/local-STAGE.sh creates exactly these directories in a new root. One archive of them is the product.
set -euo pipefail
stage=$1
shift
root=${GIHON_OUTPUT:?Gihon sets this output path}.stage
mkdir "$root"
# The native container has its own CPU limit. The browser build shares the host limit with one other check.
if [[ $stage == browser && ${TE_LOCAL_JOBS:-1} -gt 1 ]]; then
    export TE_LOCAL_JOBS=$((TE_LOCAL_JOBS / 2))
fi
bash "scripts/local-$stage.sh" "$root"
[[ $(find "$root" -mindepth 1 -maxdepth 1 -printf '%f\n' | sort) == "$(printf '%s\n' "$@" | sort)" ]] || {
    echo "Unexpected output of the $stage stage." >&2
    exit 1
}
tar --create --file "$GIHON_OUTPUT" --directory "$root" --sort=name -- "$@"
