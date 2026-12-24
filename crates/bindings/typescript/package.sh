#!/usr/bin/env bash
set -euo pipefail
usage() {
  cat >&2 <<'HELP'
Usage: bash crates/bindings/typescript/package.sh [--bundle] [--compiled DIR] SDK_PREFIX EMPTY_OUTPUT_DIRECTORY
       bash crates/bindings/typescript/package.sh --compile-only SDK_PREFIX EMPTY_OUTPUT_DIRECTORY
Build @terminal-engine/node for the target of one native SDK prefix. Prints the bundled archive path.
SDK_PREFIX is an extracted C SDK, or the output of crates/c/build-target.sh for another target.
  OUTPUT/bundled  self-contained archive with the native library
  OUTPUT/npm      JavaScript archive and the archive of its platform package
  OUTPUT/package  the staged package and its TypeScript compiler
With --bundle, build only the self-contained archive and write it directly to OUTPUT.
TE_NODE_DEPENDENCIES can name a directory with the npm archives of the build dependencies
in package.json and everything that they need. The build then uses only these archives, offline.
--compile-only stops after OUTPUT/package/dist and OUTPUT/package/native/bridge.node. It needs only the
library, header, schema and build record of the SDK.
--compiled uses dist and bridge.node from DIR instead of a compiler and npm packages.
HELP
  exit 2
}
bundle='' compiled='' compile_only=false
while [[ ${1:-} == --* ]]; do
  case $1 in
    --bundle) bundle=--bundle; shift ;;
    --compile-only) compile_only=true; shift ;;
    --compiled)
      [[ -d ${2:-} ]] || usage
      compiled=$(cd "$2" && pwd)
      shift 2 ;;
    *) usage ;;
  esac
done
[[ $# == 2 && ( $compile_only == false || -z $bundle$compiled ) ]] || usage
for path in "$1" "$2" "${TE_NODE_DEPENDENCIES:-.}"; do
  [[ -d $path ]] || { echo "Not an existing directory: $path" >&2; exit 2; }
done
source_dir=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$source_dir/../../.." && pwd)
prefix=$(cd "$1" && pwd)
output=$(cd -P "$2" && pwd)
dependencies=()
if [[ -n ${TE_NODE_DEPENDENCIES:-} ]]; then
  dependencies=("$(cd "$TE_NODE_DEPENDENCIES" && pwd)"/*.tgz)
  [[ -f ${dependencies[0]} ]] || { echo "No npm archives in $TE_NODE_DEPENDENCIES" >&2; exit 2; }
fi
case $output/ in "$root/"*) echo 'The output directory must be outside the checkout.' >&2; exit 2 ;; esac
[[ -z $(ls -A "$output") ]] || { echo 'The output directory must be empty.' >&2; exit 2; }
if [[ $compile_only == false ]]; then "${PYTHON:-python3}" "$root/scripts/native_package.py" version "$prefix" >&2; fi
package=$output/package
mkdir -p "$package/native"
cp -R "$source_dir/src" "$package/"
cp "$source_dir"/{package.json,tsconfig.json,cli.cjs} "$package/"
cp "$source_dir"/native/{bridge.cc,exports.map} "$package/native/"
for library in "$prefix"/lib/libterminal_engine_interop.{so.1,dylib}; do
  [[ ! -f $library ]] || cp "$library" "$package/native/"
done
cp "$prefix"/{LICENSE-MIT,LICENSE-APACHE,BUILD.json} "$package/"
cp -R "$prefix/notices" "$package/"
node "$source_dir/generate.mjs" "$prefix/schema.json" "$package/src"
export TERMINAL_ENGINE_SDK_PREFIX=$prefix TE_NATIVE_BUILD_ROOT=$root
if [[ -n $compiled ]]; then
  cp -R "$compiled/dist" "$package/"
  cp "$compiled/bridge.node" "$package/native/"
  chmod 755 "$package/native/bridge.node"
else
  (
    cd "$package"
    install_options=(--ignore-scripts --no-audit --no-fund --package-lock=false)
    if ((${#dependencies[@]})); then
      npm install --offline --no-save "${install_options[@]}" "${dependencies[@]}" >&2
      # Refuse archives with other versions than package.json requires.
      npm ls --all >&2
    else
      npm install --prefer-offline "${install_options[@]}" >&2
    fi
    node_modules/.bin/tsc -p tsconfig.json >&2
    node "$source_dir/build-native.mjs" >&2
  )
fi
if [[ $compile_only == true ]]; then exit 0; fi
node "$source_dir/package.mjs" "$prefix" "$package" "$output" ${bundle:+"$bundle"}
