#!/usr/bin/env bash
set -euo pipefail
usage() {
    echo 'Usage: bash crates/bindings/go/check.sh SDK_PREFIX EMPTY_OUTPUT_DIR REPLACEMENT_SDK_PREFIX [PACKAGE_ARCHIVE]' >&2
    echo 'All paths must be absolute. Requires PYTHON, REMOTE_FIXTURE, DEVICE_BIN, go and a C compiler.' >&2
}
[[ $# == 3 || $# == 4 ]] || { usage; exit 2; }
for path in "${@:1:3}"; do
    [[ $path == /* && -d $path ]] || { usage; exit 2; }
done
source_dir=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$source_dir/../../.." && pwd)
sdk=$(cd "$1" && pwd -P)
replacement=$3
out=$(cd "$2" && pwd -P)
[[ $out/ != "$root"/* ]] || { echo 'Output must be outside the checkout.' >&2; exit 2; }
[[ -z $(ls -A "$out") ]] || { echo 'Output must be an empty directory.' >&2; exit 2; }
: "${PYTHON:?Set PYTHON to the local Python interpreter}"

build=$out/build
client=$build/client
module=github.com/reyamira/terminal-engine/sdk/go
mkdir -p "$build"/{installed,cache,modules,gopath,tmp} "$build/consumer/cmd/native-proof" "$client/bin" "$out/packages"
# Preserve the exact distributable before consuming it in a different directory.
if [[ $# == 4 ]]; then
    archive=$("$PYTHON" -I "$root/scripts/native_distributions.py" retain go "$4" "$sdk" "$out/packages")
else
    archive=$("$PYTHON" -I "$source_dir/package.py" "$sdk" "$out/packages")
fi
tar -xzf "$archive" -C "$build/installed"
module_dir=$build/installed/terminal-engine-go
cp "$source_dir/proof.go" "$build/consumer/cmd/native-proof/main.go"
cat > "$build/consumer/go.mod" <<EOF
module example.invalid/terminal-engine-go-proof

go 1.23

require $module v0.0.0
replace $module => "$module_dir"
EOF
export GOTOOLCHAIN=local GOPROXY=off GOSUMDB=off GOENV=off GOWORK=off GOTELEMETRY=off
export CGO_ENABLED=1 GOCACHE="$build/cache" GOMODCACHE="$build/modules" GOPATH="$build/gopath"
export GOTMPDIR="$build/tmp" GOBIN="$client/bin"
# The installed module supplies its own native headers and link directory.
unset CGO_CFLAGS CGO_CPPFLAGS CGO_CXXFLAGS CGO_FFLAGS CGO_LDFLAGS LD_LIBRARY_PATH LD_PRELOAD
compile_client() (
    cd "$build/consumer"
    # Run the module's handle and callback tests against its bundled library.
    LD_LIBRARY_PATH="$module_dir/lib" go test "$module"
    # Keep the test program only when a later run can reuse it.
    if [[ -n ${TE_SDK_CLIENT_CACHE:-} ]]; then go test -c -o "$build/module.test" "$module"; fi
    go install -trimpath ./cmd/native-proof
)
# shellcheck source=scripts/native-client-cache.sh
source "$root/scripts/native-client-cache.sh"
te_client_cached --label go/client --base "$build" --neutral "$build" \
    --output client/bin/native-proof --output module.test \
    --input "$module_dir" --input "$build/consumer/cmd" --input "$source_dir/check.sh" \
    --tool 'go version' --tool 'cc --version' \
    -- compile_client
if ((TE_CLIENT_CACHE_HIT)); then
    # Reuse skips the compiler, never the module tests. Go runs them in the package directory.
    (cd "$module_dir" && LD_LIBRARY_PATH="$module_dir/lib" "$build/module.test")
fi
# The executable includes the Go runtime, even though the generated module does not.
go_license=${GO_LICENSE_FILE:-$(go env GOROOT)/LICENSE}
if [[ ! -f $go_license && -z ${GO_LICENSE_FILE:-} ]]; then go_license=/usr/share/licenses/go/LICENSE; fi
[[ -f $go_license ]] || { echo 'Set GO_LICENSE_FILE to the Go toolchain license.' >&2; exit 2; }
mkdir -p "$client/notices/go"
cp "$go_license" "$client/notices/go/LICENSE"
cp "$source_dir/replay.sh" "$module_dir/schema.json" "$client/"
# Keep the extracted package through sealing so every proof runs with its library.
mv "$build/installed" "$out/installed"
module_dir=$out/installed/terminal-engine-go

"$PYTHON" -I "$root/scripts/native-sdk-baseline.py" seal "$out"
bash "$root/scripts/replay-native-client.sh" "$out/client" "$module_dir" "$replacement"
rm -rf -- "$out/installed"
echo 'Go module archive, module tests, API parity, local, remote and device proofs, and unchanged-client replacement: passed'
