#!/usr/bin/env bash
set -euo pipefail

zig=$(command -v zig)
if [[ ${1:-} != build || -z ${OUT_DIR:-} || $PWD != "$OUT_DIR/ghostty-vt-source" ]]; then
    exec "$zig" "$@"
fi

# Cargo has already staged and adapted the pinned source. Keep its path and
# unchanged file inodes stable across package checks, without sharing installs.
umask 077
root=$HOME/.cache/terminal-engine-verify
variant=native
[[ -z ${CARGO_FEATURE_OSC_CONTEXT:-} ]] || variant=osc-context
workspace=$root/$variant
mkdir -p "$workspace/source" "$workspace/zig-cache" "$root/zig-pkg"
exec 9>"$root/build.lock"
flock 9
rsync --recursive --links --perms --checksum --delete "$PWD/" "$workspace/source/"

args=("$@")
for ((i = 1; i < ${#args[@]}; i++)); do
    if [[ ${args[i]} == --cache-dir ]]; then
        ((i += 1))
        args[i]=$workspace/zig-cache
    fi
done
export ZIG_LOCAL_PKG_DIR=$root/zig-pkg
cd "$workspace/source"
"$zig" "${args[@]}"
