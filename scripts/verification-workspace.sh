#!/usr/bin/env bash
# Run a verification command with private Cargo output and remove it on exit.
te_verify_run() {
    local root=$1 name=$2
    shift 2
    mkdir -p "$root/target/verification"
    TE_VERIFY_WORK=
    trap '[[ -z ${TE_VERIFY_WORK:-} ]] || rm -rf -- "$TE_VERIFY_WORK"' EXIT
    trap 'te_verify_interrupt 129' HUP
    trap 'te_verify_interrupt 130' INT
    trap 'te_verify_interrupt 143' TERM
    TE_VERIFY_WORK=$(mktemp -d "$root/target/verification/$name.XXXXXXXX")
    export CARGO_TARGET_DIR="$TE_VERIFY_WORK/cargo"
    export CARGO_BUILD_BUILD_DIR="$CARGO_TARGET_DIR"

    # Wait for a separate process group so a signal can stop the whole build.
    set -m
    ( trap - EXIT HUP INT TERM; set +m; "$@" ) </dev/null &
    wait -f "$!"
}

te_verify_interrupt() {
    local worker=${!:-}
    trap '' HUP INT TERM
    if [[ -n $worker ]]; then
        kill -TERM -- "-$worker" 2>/dev/null || :
        wait -f "$worker" || :
    fi
    exit "$1"
}
