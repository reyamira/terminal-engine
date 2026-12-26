#!/usr/bin/env bash
# Package both browser modules and write the npm archive to DIR. Print its path.
set -euo pipefail
[[ $# == 1 || ( $# == 3 && ${2:-} == --prebuilt-base ) ]] || {
  echo 'Usage: crates/wasm/package.sh DIR [--prebuilt-base DIR]' >&2
  exit 2
}
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
mkdir -p -- "$1"
output=$(cd -- "$1" && pwd)

if [[ $# == 3 ]]; then
  mkdir -p -- "$here/example/pkg"
  cp -- "$3/"* "$here/example/pkg/"
  bash "$here/build.sh" --webgpu >&2
else
  bash "$here/build.sh" >&2
fi
python3 -B "$here/notices.py" base "$here/example/pkg"
python3 -B "$here/notices.py" webgpu "$here/example/pkg-webgpu"
cd -- "$here"
archive=$(npm pack --silent --ignore-scripts --pack-destination "$output")
printf '%s\n' "$output/$archive"
