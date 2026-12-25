#!/usr/bin/env bash
# Build both browser modules and write the npm archive to DIR. Print its path.
set -euo pipefail
[[ $# == 1 ]] || { echo 'Usage: crates/wasm/package.sh DIR' >&2; exit 2; }
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
mkdir -p -- "$1"
output=$(cd -- "$1" && pwd)

bash "$here/build.sh" >&2
python3 -B "$here/notices.py" base "$here/example/pkg"
python3 -B "$here/notices.py" webgpu "$here/example/pkg-webgpu"
cd -- "$here"
archive=$(npm pack --silent --ignore-scripts --pack-destination "$output")
printf '%s\n' "$output/$archive"
