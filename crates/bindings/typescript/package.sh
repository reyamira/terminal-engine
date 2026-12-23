#!/usr/bin/env bash
set -euo pipefail
if (($# != 2)); then
  echo 'Usage: bash crates/bindings/typescript/package.sh SDK_PREFIX EMPTY_OUTPUT_DIRECTORY' >&2
  exit 2
fi
source_dir=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$source_dir/../../.." && pwd)
prefix=$1
output=$2
for path in "$prefix" "$output"; do
  [[ $path == /* && -d $path ]] || { echo 'Arguments must be absolute existing directories.' >&2; exit 2; }
done
output=$(cd -P "$output" && pwd)
case $output/ in "$root/"*) echo 'The output directory must be outside the checkout.' >&2; exit 2 ;; esac
[[ -z $(ls -A "$output") ]] || { echo 'The output directory must be empty.' >&2; exit 2; }
python=${PYTHON:-python3}
package_tool=$root/scripts/native_package.py
version=$("$python" "$package_tool" version "$prefix")
package=$output/package
mkdir -p "$package/src" "$package/native"
cp "$prefix/lib/libterminal_engine_interop.so.1" "$package/native/"
cp "$source_dir/package.json" "$source_dir/tsconfig.json" "$source_dir/generate.mjs" "$source_dir/build-native.mjs" "$package/"
cp "$source_dir/src/runtime.ts" "$package/src/"
cp "$source_dir/native/bridge.cc" "$package/native/"
cp "$prefix/LICENSE-MIT" "$prefix/LICENSE-APACHE" "$prefix/BUILD.json" "$package/"
cp -R "$prefix/notices" "$package/"
node - "$version" "$package/package.json" <<'JS'
const fs = require('node:fs');
const [, , version, path] = process.argv;
const pkg = JSON.parse(fs.readFileSync(path, 'utf8'));
pkg.version = version;
fs.writeFileSync(path, JSON.stringify(pkg, null, 2) + '\n');
JS
node "$package/generate.mjs" "$prefix/schema.json" "$package/src"
(
  cd "$package"
  npm install --ignore-scripts --no-audit --no-fund --prefer-offline >&2
  compile_package() {
    TERMINAL_ENGINE_SDK_PREFIX=$prefix TE_NATIVE_BUILD_ROOT=$root \
      TE_NATIVE_BUILD_ENV=$root/scripts/native-build-env.sh npm run build >&2
  }
  # shellcheck source=scripts/native-client-cache.sh
  source "$root/scripts/native-client-cache.sh"
  te_client_cached --label typescript/package --base "$package" --output dist --output native/bridge.node \
    --input "$package" --input "$prefix/include" --input "$source_dir/package.sh" \
    --input "$root/scripts/native-build-env.sh" \
    --input "$root/crates/native/libghostty-vt-sys/native/compiler-paths.sh" \
    --tool 'node --version' --tool "${CXX:-c++} --version" \
    -- compile_package
  node - <<'JS'
const fs = require('node:fs');
const pkg = JSON.parse(fs.readFileSync('package.json', 'utf8'));
delete pkg.scripts;
delete pkg.devDependencies;
fs.writeFileSync('package.json', JSON.stringify(pkg, null, 2) + '\n');
JS
  npm pack --ignore-scripts --pack-destination "$output" >&2
)
shopt -s nullglob
archives=("$output/"*.tgz)
if ((${#archives[@]} != 1)); then
  echo 'Expected exactly one npm package archive.' >&2
  exit 1
fi
printf '%s\n' "${archives[0]}"
