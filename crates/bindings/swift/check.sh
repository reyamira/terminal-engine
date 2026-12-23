#!/usr/bin/env bash
set -euo pipefail
usage() {
    echo 'Usage: bash crates/bindings/swift/check.sh SDK_PREFIX EMPTY_OUTPUT_DIR REPLACEMENT_SDK_PREFIX' >&2
    echo 'All paths must be absolute. Requires PYTHON, REMOTE_FIXTURE, DEVICE_BIN, swift, tar and ldd; replay requires the installed Swift runtime.' >&2
}
[[ $# == 3 ]] || { usage; exit 2; }
for path in "$@"; do
    [[ $path == /* && -d $path ]] || { usage; exit 2; }
done
bindings=$(cd -P "$(dirname "$0")/.." && pwd)
root=$(cd "$bindings/../.." && pwd)
sdk=$1 replacement=$3
out=$(cd "$2" && pwd -P)
[[ $out/ != "$root"/* ]] || { echo 'The output directory must be outside the checkout.' >&2; exit 2; }
[[ -z $(ls -A "$out") ]] || { echo 'The output directory must be empty.' >&2; exit 2; }
: "${PYTHON:?Set PYTHON to the shared Python interpreter}"
library=lib/libterminal_engine_interop.so.1
build=$out/build
consumer=$build/consumer
mkdir -p "$build/installed" "$consumer"/Sources/{LocalProof,RemoteProof,DeviceProof,APIParity}
export XDG_CACHE_HOME="$build/cache"
export SWIFTPM_MODULECACHE_OVERRIDE="$build/module-cache" CLANG_MODULE_CACHE_PATH="$build/module-cache"
"$PYTHON" -I "$bindings/swift/parity.py" "$sdk/schema.json" "$consumer/Sources/APIParity/schema.swift"

# The isolated consumer validates compilation after extraction; do not build twice.
bash "$bindings/package-native.sh" swift --skip-build --directory --out-dir "$build/generated" --library "$sdk/$library"
tar -xzf "$build/generated/swift-package.tar.gz" -C "$build/installed"
cp "$bindings/swift/proof.swift" "$consumer/Sources/LocalProof/proof.swift"
cp "$bindings/swift/remote-proof.swift" "$consumer/Sources/RemoteProof/proof.swift"
cp "$bindings/swift/device-proof.swift" "$consumer/Sources/DeviceProof/proof.swift"
cat > "$consumer/Package.swift" <<'SWIFT'
// swift-tools-version: 5.9
import PackageDescription
let sdk: Target.Dependency = .product(name: "TerminalEngine", package: "swift-package")
let package = Package(
    name: "InstalledSwiftProof",
    dependencies: [.package(path: "../installed/swift-package")],
    targets: [
        .target(name: "APIParity", dependencies: [sdk]),
        .executableTarget(name: "LocalProof", dependencies: [sdk, "APIParity"]),
        .executableTarget(name: "RemoteProof", dependencies: [sdk, "APIParity"]),
        .executableTarget(name: "DeviceProof", dependencies: [sdk, "APIParity"]),
    ]
)
SWIFT
options=(--package-path "$consumer" --scratch-path "$build/products"
    --cache-path "$build/cache/swiftpm" --configuration release)
# Routine CI checks keep the installed consumer and replay, without optimization.
if [[ ${TE_CI_SWIFT_ONONE:-0} == 1 ]]; then
    options+=(-Xswiftc -Onone)
fi
swift build "${options[@]}"
binaries=$(swift build "${options[@]}" --show-bin-path)

client=$build/client
mkdir -p "$client"/{bin,lib}
cp "$binaries"/{LocalProof,RemoteProof,DeviceProof} "$binaries"/*.so "$client/bin/"
cp "$sdk/$library" "$client/lib/"
cp "$bindings/conformance/local-pty.tsv" "$bindings/swift/replay.sh" "$sdk/schema.json" "$client/"

"$PYTHON" -I "$root/scripts/native-sdk-baseline.py" seal "$out"
bash "$root/scripts/replay-native-client.sh" "$out/client" "$sdk" "$replacement"
echo 'Swift installed package, API parity, local, remote and device proofs, and unchanged-client replacement: passed'
