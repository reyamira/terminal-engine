#!/usr/bin/env bash
set -euo pipefail
usage() {
  cat <<'HELP'
Usage: bash crates/bindings/typescript/package.sh [--bundle] SDK_PREFIX OUTPUT_DIRECTORY
Build the self-contained @terminal-engine/node archive for Linux x64 with glibc, and print its path.
SDK_PREFIX is an extracted C SDK. The archive contains its library, build record and notices.
Then install the archive in a temporary project and test it with check-package.mjs.
--bundle only builds the archive.
Requires node, npm, a C++ compiler (CXX), Python 3.11+ and the Node.js headers. The headers come from
NODE_INCLUDE_DIR, or from ../include/node beside the node program.
npm downloads the TypeScript compiler and the Node.js types if its cache does not have them.
HELP
}
check=true
case ${1:-} in
  --help|-h) usage; exit 0 ;;
  --bundle) check=false; shift ;;
esac
[[ $# == 2 && -d $1 ]] || { usage >&2; exit 2; }
export LC_ALL=C
source_dir=$(cd -P "$(dirname "$0")" && pwd)
sdk=$(cd "$1" && pwd)
mkdir -p "$2"
output=$(cd "$2" && pwd)
python=${PYTHON:-python3}
native_package=$source_dir/../../c/native_package.py
version=$("$python" "$native_package" check "$sdk")
headers=${NODE_INCLUDE_DIR:-$(node -p 'require("node:path").resolve(process.execPath, "../../include/node")')}
[[ -f $headers/node_api.h ]] || { echo 'Missing Node.js headers; set NODE_INCLUDE_DIR.' >&2; exit 2; }

package=$(mktemp -d)
trap 'rm -rf -- "$package"' EXIT
cp -R "$source_dir"/{src,native,package.json,tsconfig.json,cli.cjs} "$sdk"/{LICENSE-MIT,LICENSE-APACHE,BUILD.json,notices} "$package/"
cp "$sdk/lib/libterminal_engine_interop.so.1" "$package/native/"
node "$source_dir/generate.mjs" "$sdk/schema.json" "$package/src"
cd "$package"
npm install --prefer-offline --ignore-scripts --no-audit --no-fund --package-lock=false >&2
node_modules/.bin/tsc -p tsconfig.json >&2
# The export map keeps C++ runtime symbols apart from those of the Node.js process.
"${CXX:-c++}" -std=c++17 -O2 -fPIC -shared -pthread -fvisibility=hidden \
  -DNAPI_VERSION=8 -DNODE_GYP_MODULE_NAME=terminal_engine_bridge \
  "-ffile-prefix-map=$headers=/node-headers" "-ffile-prefix-map=$sdk=/native-sdk" \
  -I "$headers" -I "$sdk/include" native/bridge.cc -o native/bridge.node \
  -ldl -Wl,--strip-debug -Wl,--version-script=native/exports.map
"$python" "$native_package" limits native/bridge.node
npm pkg set "version=$version"
npm pkg delete devDependencies
archive=$output/terminal-engine-node-$version-x86_64-unknown-linux-gnu.tgz
mv "$(npm pack --silent --ignore-scripts)" "$archive"
if $check; then node "$source_dir/check-package.mjs" "$archive" "$sdk/schema.json" "$package/node_modules" >&2; fi
printf '%s\n' "$archive"
