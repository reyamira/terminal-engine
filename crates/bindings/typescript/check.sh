#!/usr/bin/env bash
set -euo pipefail
usage() {
  echo 'Usage: bash crates/bindings/typescript/check.sh SDK_PREFIX EMPTY_OUTPUT_DIR REPLACEMENT_SDK_PREFIX' >&2
  echo 'All paths must be absolute. Requires PYTHON, REMOTE_FIXTURE, DEVICE_BIN, node and npm.' >&2
}
[[ $# == 3 ]] || { usage; exit 2; }
for path in "$@"; do
  [[ $path == /* && -d $path ]] || { usage; exit 2; }
done
source_dir=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$source_dir/../../.." && pwd)
sdk=$1 replacement=$3
out=$(cd "$2" && pwd -P)
[[ $out/ != "$root"/* ]] || { echo 'The output directory must be outside the checkout.' >&2; exit 2; }
[[ -z $(ls -A "$out") ]] || { echo 'The output directory must be empty.' >&2; exit 2; }
: "${PYTHON:?Set PYTHON to the fixture Python executable}"

build=$out/build
client=$build/client
mkdir -p "$build/package" "$client"
archive=$(bash "$source_dir/package.sh" "$sdk" "$build/package")
package=$build/package/package
printf '{"name":"terminal-engine-installed-consumer","private":true}\n' > "$client/package.json"
npm install --prefix "$client" --ignore-scripts --no-audit --no-fund --prefer-offline "$archive"
cp "$source_dir/proof.ts" "$source_dir/replay.sh" "$sdk/schema.json" "$client/"
"$package/node_modules/.bin/tsc" --strict --target ES2022 --module CommonJS --moduleResolution Node \
  --esModuleInterop --skipLibCheck --typeRoots "$package/node_modules/@types" --outDir "$client/dist" "$client/proof.ts"

"$PYTHON" -I "$root/scripts/native-sdk-baseline.py" seal "$out"
bash "$root/scripts/replay-native-client.sh" "$out/client" "$sdk" "$replacement"
echo 'TypeScript installed package, API parity, local, remote and device proofs, and unchanged-client replacement: passed'
