#!/usr/bin/env bash
# Source this file. It runs the producers of the Alpine products as the user of this checkout.

# Print the ID of BASE with SETUP added. Docker keeps the finished layers, so later stages start at once.
te_alpine_image() {
    local base=$1 setup=$2 log status=0
    log=$(mktemp)
    printf 'FROM %s\nRUN %s\n' "$base" "$setup" | docker build --quiet - 2> "$log" || status=$?
    # Gihon compares the output of tool probes. Show the varying progress messages only after a failure.
    if ((status)); then cat "$log" >&2; fi
    rm -f -- "$log"
    return "$status"
}

# Print every installed package and compiler of IMAGE. This is the tool identity of its products.
te_alpine_tools() {
    docker run --rm --network none "$1" sh -ec '
        cat /etc/alpine-release
        apk info --verbose 2>/dev/null | sort
        if command -v rustc >/dev/null; then rustc -vV; cargo --version; fi
        if command -v node >/dev/null; then node -p "JSON.stringify(process.versions)"; fi
        if [ -x /opt/python-tools/bin/python ]; then /opt/python-tools/bin/python -m pip --disable-pip-version-check freeze --all; fi
    '
}

# Run COMMAND in IMAGE with the private input tree at /work, the STATE directory at /state, and the paths of
# Gihon for this product. OPTIONS holds more Docker options.
te_alpine_run() {
    local image=$1 tree=$2 state=$3 scratch name
    shift 3
    scratch=$(dirname "$GIHON_OUTPUT")
    local paths=(-e GIHON_OUTPUT)
    while IFS= read -r name; do paths+=(-e "$name"); done < <(compgen -e | grep '^GIHON_DEP_' || :)
    mkdir -p "$state/home"
    docker run --rm --init --user "$(id -u):$(id -g)" "${paths[@]}" -e TE_PLATFORM_STATE=/state -e HOME=/state/home \
        -v "$tree:/work:ro" -v "$state:/state" -v "$scratch:$scratch" -w /work \
        ${OPTIONS[@]+"${OPTIONS[@]}"} "$image" "$@"
}
