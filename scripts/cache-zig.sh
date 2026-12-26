#!/usr/bin/env bash
set -euo pipefail

zig=$(command -v zig)
if [[ ${1:-} != build || -z ${OUT_DIR:-} || $PWD != "$OUT_DIR/ghostty-vt-source" ]]; then
    exec "$zig" "$@"
fi

# Cargo has already staged and adapted the pinned source. Keep its path and
# unchanged file inodes stable across builds, without sharing installs.
umask 077
root=${TE_ZIG_BUILD_CACHE:-$HOME/.cache/terminal-engine-verify}
variant=native
if [[ -n ${TE_ZIG_BUILD_CACHE:-} ]]; then
    for arg in "$@"; do
        [[ $arg != -Dtarget=wasm* ]] || variant=wasm
    done
    [[ -z ${CARGO_FEATURE_OSC_CONTEXT:-} ]] || variant+=-osc-context
    workspace=$root/$variant
    lock=$workspace/build.lock
    packages=$workspace/zig-pkg
else
    # Preserve the verification cache layout and its single shared lock.
    [[ -z ${CARGO_FEATURE_OSC_CONTEXT:-} ]] || variant=osc-context
    workspace=$root/$variant
    lock=$root/build.lock
    packages=$root/zig-pkg
fi
mkdir -p "$workspace/source" "$workspace/zig-cache" "$packages"
exec 9>"$lock"
flock 9
rsync --recursive --links --perms --checksum --delete "$PWD/" "$workspace/source/"

args=("$@")
for ((i = 1; i < ${#args[@]}; i++)); do
    if [[ ${args[i]} == --cache-dir ]]; then
        ((i += 1))
        args[i]=$workspace/zig-cache
    fi
done
export ZIG_LOCAL_PKG_DIR=$packages
cd "$workspace/source"
"$zig" "${args[@]}"
