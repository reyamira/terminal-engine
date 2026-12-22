#!/usr/bin/env bash
set -euo pipefail
usage() {
    echo 'Usage: bash crates/bindings/go/check.sh SDK_PREFIX EMPTY_OUTPUT_DIR REPLACEMENT_SDK_PREFIX' >&2
    echo 'All paths must be absolute. Requires PYTHON, REMOTE_FIXTURE, DEVICE_BIN, go and a C compiler.' >&2
}
[[ $# == 3 ]] || { usage; exit 2; }
for path in "$@"; do
    [[ $path == /* && -d $path ]] || { usage; exit 2; }
done
source_dir=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$source_dir/../../.." && pwd)
sdk=$(cd "$1" && pwd -P)
replacement=$3
out=$(cd "$2" && pwd -P)
[[ -z $(ls -A "$out") ]] || { echo 'Output must be an empty directory.' >&2; exit 2; }
: "${PYTHON:?Set PYTHON to the local Python interpreter}"

build=$out/build
client=$build/client
module=github.com/reyamira/terminal-engine/sdk/go
mkdir -p "$build"/{sdk,link,cache,modules,gopath,tmp} "$build/consumer/cmd/native-proof" "$client/bin"
"$PYTHON" -I "$source_dir/generate.py" "$sdk/schema.json" "$build/sdk"
ln -s "$sdk/lib/libterminal_engine_interop.so.1" "$build/link/libterminal_engine_interop.so"
cp "$source_dir/proof.go" "$build/consumer/cmd/native-proof/main.go"
cat > "$build/consumer/go.mod" <<EOF
module example.invalid/terminal-engine-go-proof

go 1.23

require $module v0.0.0
replace $module => "$build/sdk"
EOF
export GOTOOLCHAIN=local GOPROXY=off GOSUMDB=off GOENV=off GOWORK=off GOTELEMETRY=off
export CGO_ENABLED=1 GOCACHE="$build/cache" GOMODCACHE="$build/modules" GOPATH="$build/gopath"
export GOTMPDIR="$build/tmp" GOBIN="$client/bin"
export CGO_CFLAGS="-I$sdk/include" CGO_LDFLAGS="-L$build/link"
(
    cd "$build/consumer"
    # The generated module contains its own handle and callback lifetime tests.
    LD_LIBRARY_PATH="$sdk/lib" go test "$module"
    go install -trimpath ./cmd/native-proof
)
# The executable includes the Go runtime, even though the generated module does not.
go_license=${GO_LICENSE_FILE:-$(go env GOROOT)/LICENSE}
if [[ ! -f $go_license && -z ${GO_LICENSE_FILE:-} ]]; then go_license=/usr/share/licenses/go/LICENSE; fi
[[ -f $go_license ]] || { echo 'Set GO_LICENSE_FILE to the Go toolchain license.' >&2; exit 2; }
mkdir -p "$client/notices/go"
cp "$go_license" "$client/notices/go/LICENSE"
cp "$source_dir/replay.sh" "$sdk/schema.json" "$client/"

"$PYTHON" -I "$root/scripts/native-sdk-baseline.py" seal "$out"
bash "$root/scripts/replay-native-client.sh" "$out/client" "$sdk" "$replacement"
echo 'Go module tests, API parity, local, remote and device proofs, and unchanged-client replacement: passed'
