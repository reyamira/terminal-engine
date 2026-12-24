#!/usr/bin/env bash
set -euo pipefail
usage() {
  echo 'Usage: bash crates/bindings/typescript/client.sh SDK_PREFIX EMPTY_OUTPUT_DIR PACKAGE_ARCHIVE' >&2
  echo 'Install one self-contained Node package and compile its consumer in EMPTY_OUTPUT_DIR/client.' >&2
  echo 'Also check the installed npm delivery of the same files.' >&2
  echo 'All paths must be absolute. Requires node and npm. PYTHON defaults to python3.' >&2
  echo 'TE_NODE_DEPENDENCIES can name a directory with the npm archives of the build dependencies.' >&2
}
[[ $# == 3 ]] || { usage; exit 2; }
for path in "$1" "$2"; do
  [[ $path == /* && -d $path ]] || { usage; exit 2; }
done
source_dir=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$source_dir/../../.." && pwd)
sdk=$1
out=$(cd "$2" && pwd -P)
[[ $out/ != "$root"/* ]] || { echo 'The output directory must be outside the checkout.' >&2; exit 2; }
[[ -z $(ls -A "$out") ]] || { echo 'The output directory must be empty.' >&2; exit 2; }
PYTHON=${PYTHON:-python3}

build=$out/build
client=$build/client
runtime=$build/runtime
mkdir -p "$build/package" "$client" "$runtime"
for tool in node npm bash; do
  ln -s "$(type -P "$tool")" "$runtime/$tool"
done
package=$build/package/package
archive=$("$PYTHON" -I "$root/scripts/native_distributions.py" retain typescript "$3" "$sdk" "$build/packages")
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
"$package/node_modules/.bin/tsc" --strict --target ES2022 --module CommonJS --moduleResolution Node \
  --esModuleInterop --skipLibCheck --typeRoots "$package/node_modules/@types" --outDir "$client/dist" "$client/proof.ts"
rm "$client/proof.ts"
"$PYTHON" -I "$root/scripts/native-sdk-baseline.py" seal "$out"
