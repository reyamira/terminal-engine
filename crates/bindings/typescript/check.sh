#!/usr/bin/env bash
set -euo pipefail
usage() {
  echo 'Usage: bash crates/bindings/typescript/check.sh SDK_PREFIX EMPTY_OUTPUT_DIR REPLACEMENT_SDK_PREFIX [PACKAGE_ARCHIVE]' >&2
  echo 'All paths must be absolute. Requires PYTHON, REMOTE_FIXTURE, DEVICE_BIN, node and npm.' >&2
}
[[ $# == 3 || $# == 4 ]] || { usage; exit 2; }
for path in "${@:1:3}"; do
  [[ $path == /* && -d $path ]] || { usage; exit 2; }
done
source_dir=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$source_dir/../../.." && pwd)
sdk=$1 replacement=$3
out=$(cd "$2" && pwd -P)
[[ $out/ != "$root"/* ]] || { echo 'The output directory must be outside the checkout.' >&2; exit 2; }
[[ -z $(ls -A "$out") ]] || { echo 'The output directory must be empty.' >&2; exit 2; }
: "${PYTHON:?Set PYTHON to the fixture Python executable}"
: "${REMOTE_FIXTURE:?Set REMOTE_FIXTURE to the absolute remote fixture executable}"
: "${DEVICE_BIN:?Set DEVICE_BIN to the absolute device executable}"
PYTHON=$(command -v "$PYTHON")
export PYTHON
for executable in PYTHON REMOTE_FIXTURE DEVICE_BIN; do
  [[ ${!executable} == /* && -x ${!executable} ]] || { echo "$executable must be an absolute executable path." >&2; exit 2; }
done

build=$out/build
client=$build/client
mkdir -p "$build/package" "$client" "$out/packages"
runtime=$(mktemp -d "$out/runtime.XXXXXXXX")
trap 'rm -rf -- "$runtime"' EXIT
for tool in node npm bash dirname mktemp rm find sort xargs sha256sum install mv cmp diff mkdir stty mkfifo cat head tr yes; do
  ln -s "$(type -P "$tool")" "$runtime/$tool"
done
package=$build/package/package
if [[ $# == 4 ]]; then
  archive=$("$PYTHON" -I "$root/scripts/native_distributions.py" retain typescript "$4" "$sdk" "$out/packages")
  tar -xzf "$archive" -C "$build/package"
  # Repack the same native bytes as the split npm delivery, without a native build.
  cp "$source_dir/package.json" "$package/"
  dependencies=()
  if [[ -n ${TE_NODE_DEPENDENCIES:-} ]]; then
    dependencies=("$(cd "$TE_NODE_DEPENDENCIES" && pwd)"/*.tgz)
    [[ -f ${dependencies[0]} ]] || { echo "No npm archives in $TE_NODE_DEPENDENCIES" >&2; exit 2; }
  fi
  (
    cd "$package"
    install_options=(--ignore-scripts --no-audit --no-fund --package-lock=false)
    if ((${#dependencies[@]})); then
      npm install --offline --no-save "${install_options[@]}" "${dependencies[@]}" >&2
      npm ls --all >&2
    else
      npm install --prefer-offline "${install_options[@]}" >&2
    fi
  )
  repacked=$(node "$source_dir/package.mjs" "$sdk" "$package" "$build/package")
  if ! cmp -s "$archive" "$repacked"; then
    echo 'Keeping the supplied bundled archive instead of the npm repack.' >&2
    cp "$archive" "$repacked"
  fi
else
  archive=$(bash "$source_dir/package.sh" "$sdk" "$build/package")
fi
# Install and exercise both deliveries before sealing deletes the producer output.
node "$source_dir/check-package.mjs" "$build/package"
printf '{"name":"terminal-engine-installed-consumer","private":true}\n' > "$client/package.json"
(
  export PATH=$runtime
  for tool in cargo rustc zig cc c++ gcc g++ make; do
    if command -v "$tool" >/dev/null; then
      echo "Build tool remains visible to the installed consumer: $tool" >&2
      exit 1
    fi
  done
  npm install --prefix "$client" --offline --ignore-scripts --no-audit --no-fund --no-save --package-lock=false "$archive"
)
cp "$source_dir/proof.ts" "$source_dir/replay.sh" "$sdk/schema.json" "$client/"
compile_proof() {
  "$package/node_modules/.bin/tsc" --strict --target ES2022 --module CommonJS --moduleResolution Node \
    --esModuleInterop --skipLibCheck --typeRoots "$package/node_modules/@types" --outDir "$client/dist" "$client/proof.ts"
}
# shellcheck source=scripts/native-client-cache.sh
source "$root/scripts/native-client-cache.sh"
te_client_cached --label typescript/proof --base "$client" --output dist \
  --input "$client/proof.ts" --input "$client/node_modules/@terminal-engine/node" \
  --input "$package/node_modules" --input "$source_dir/check.sh" --tool 'node --version' \
  -- compile_proof
rm "$client/proof.ts"
if [[ $# == 3 ]]; then cp "$archive" "$out/packages/"; fi

"$PYTHON" -I "$root/scripts/native-sdk-baseline.py" seal "$out"
unset NODE_PATH NODE_OPTIONS
# Keep only runtime and fixture tools visible after deleting the producer.
export PATH=$runtime
# The consumer first loads the archive's bundled library without SDK overrides.
(
  unset LD_LIBRARY_PATH LD_PRELOAD PYTHONPATH PYTHONHOME
  unset TERMINAL_ENGINE_LIBRARY TERMINAL_ENGINE_SDK_PREFIX
  cd "$out/client"
  export DEVICE_FIXTURE=$root/scripts/native-device-fixture.py PYTHONDONTWRITEBYTECODE=1
  bash "$out/client/replay.sh" --bundled
)
bash "$root/scripts/replay-native-client.sh" "$out/client" "$sdk" "$replacement"
echo 'Node.js self-contained and platform npm archives, isolated installed API parity, local, remote and device proofs, and unchanged-client replacement: passed'
