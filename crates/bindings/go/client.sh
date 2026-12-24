#!/usr/bin/env bash
set -euo pipefail
usage() {
    echo 'Usage: bash crates/bindings/go/client.sh SDK_PREFIX EMPTY_OUTPUT_DIR PACKAGE_ARCHIVE' >&2
    echo 'Install one Go module archive, run its tests and build its consumer in EMPTY_OUTPUT_DIR/client.' >&2
    echo 'All paths must be absolute. Requires go and a C compiler. PYTHON defaults to python3.' >&2
}
[[ $# == 3 ]] || { usage; exit 2; }
for path in "$1" "$2"; do
    [[ $path == /* && -d $path ]] || { usage; exit 2; }
done
source_dir=$(cd -P "$(dirname "$0")" && pwd)
root=$(cd "$source_dir/../../.." && pwd)
sdk=$(cd "$1" && pwd -P)
out=$(cd "$2" && pwd -P)
[[ $out/ != "$root"/* ]] || { echo 'Output must be outside the checkout.' >&2; exit 2; }
[[ -z $(ls -A "$out") ]] || { echo 'Output must be an empty directory.' >&2; exit 2; }
PYTHON=${PYTHON:-python3}

build=$out/build
client=$build/client
module=github.com/reyamira/terminal-engine/sdk/go
mkdir -p "$build"/{installed,cache,modules,gopath,tmp} "$build/consumer/cmd/native-proof" "$client/bin"
archive=$("$PYTHON" -I "$root/scripts/native_distributions.py" retain go "$3" "$sdk" "$build/packages")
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
(
    cd "$build/consumer"
    # Run the module's handle and callback tests against its bundled library.
    LD_LIBRARY_PATH="$module_dir/lib" go test "$module"
    go install -trimpath ./cmd/native-proof
)
# The executable includes the Go runtime, even though the generated module does not.
go_license=${GO_LICENSE_FILE:-$(go env GOROOT)/LICENSE}
if [[ ! -f $go_license && -z ${GO_LICENSE_FILE:-} ]]; then go_license=/usr/share/licenses/go/LICENSE; fi
[[ -f $go_license ]] || { echo 'Set GO_LICENSE_FILE to the Go toolchain license.' >&2; exit 2; }
mkdir -p "$client/notices/go"
cp "$go_license" "$client/notices/go/LICENSE"
cp "$source_dir/replay.sh" "$module_dir/schema.json" "$client/"
# Go keeps its module cache read-only, and sealing deletes the build directory.
chmod -R u+w "$build/modules"
"$PYTHON" -I "$root/scripts/native-sdk-baseline.py" seal "$out"
