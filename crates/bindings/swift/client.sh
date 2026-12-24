#!/usr/bin/env bash
set -euo pipefail
usage() {
    echo 'Usage: bash crates/bindings/swift/client.sh SDK_PREFIX EMPTY_OUTPUT_DIR PACKAGE_ARCHIVE' >&2
    echo 'Install one Swift package archive and build its consumer in EMPTY_OUTPUT_DIR/client.' >&2
    echo 'All paths must be absolute. Requires Swift and tar; consumers need no Rust or Zig. PYTHON defaults to python3.' >&2
}
[[ $# == 3 ]] || { usage; exit 2; }
for path in "$1" "$2"; do
    [[ $path == /* && -d $path ]] || { usage; exit 2; }
done
bindings=$(cd -P "$(dirname "$0")/.." && pwd)
root=$(cd "$bindings/../.." && pwd)
sdk=$1
out=$(cd "$2" && pwd -P)
[[ $out/ != "$root"/* ]] || { echo 'The output directory must be outside the checkout.' >&2; exit 2; }
[[ -z $(ls -A "$out") ]] || { echo 'The output directory must be empty.' >&2; exit 2; }
PYTHON=${PYTHON:-python3}
swift=$(command -v swift)
library=lib/libterminal_engine_interop.so.1
build=$out/build
consumer=$build/consumer
mkdir -p "$build/installed" "$build"/{home,tmp,tools} \
    "$consumer"/Sources/{LocalProof,RemoteProof,DeviceProof,APIParity}
export XDG_CACHE_HOME="$build/cache"
export SWIFTPM_MODULECACHE_OVERRIDE="$build/module-cache" CLANG_MODULE_CACHE_PATH="$build/module-cache"
"$PYTHON" -I "$bindings/swift/parity.py" "$sdk/schema.json" "$consumer/Sources/APIParity/schema.swift"

archive=$("$PYTHON" -I "$root/scripts/native_distributions.py" retain swift "$3" "$sdk" "$build/packages")
tar -xzf "$archive" -C "$build/installed"
installed=$build/installed/swift-package
cmp "$sdk/$library" "$installed/$library"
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
# Full checks keep release optimization; routine CI adds -Onone.
options=(--package-path "$consumer" --scratch-path "$build/products"
    --cache-path "$build/cache/swiftpm" --configuration release)
strip_debug=()
# GNU ld must resolve the native dependency without a build-directory runtime path.
if [[ $(uname -s) == Linux ]]; then
    command -v ld.bfd >/dev/null || { echo 'Linux Swift proofs require GNU ld.bfd.' >&2; exit 2; }
    command -v objcopy >/dev/null || { echo 'Linux Swift proofs require objcopy.' >&2; exit 2; }
    strip_debug=(objcopy --strip-debug)
    options+=(-Xswiftc -use-ld=bfd)
fi
# Routine CI checks keep the installed consumer and replay, without optimization.
if [[ ${TE_CI_SWIFT_ONONE:-0} == 1 ]]; then
    options+=(-Xswiftc -Onone)
fi
# The consumer has only its Swift/C toolchain, private caches and the extracted package.
# No Cargo, rustc or Zig command is available on its PATH.
for tool in swift swiftc clang clang++ cc c++ gcc g++ ld ld.bfd ld.lld lld ar ranlib \
    pkg-config sh bash env uname getconf; do
    if executable=$(command -v "$tool"); then
        ln -s "$executable" "$build/tools/$tool"
    fi
done
consume() {
    env -i HOME="$build/home" PATH="$build/tools" TMPDIR="$build/tmp" \
        XDG_CACHE_HOME="$XDG_CACHE_HOME" \
        SWIFTPM_MODULECACHE_OVERRIDE="$SWIFTPM_MODULECACHE_OVERRIDE" \
        CLANG_MODULE_CACHE_PATH="$CLANG_MODULE_CACHE_PATH" \
        "$swift" build "${options[@]}" "$@"
}
client=$build/client
mkdir -p "$client"/{bin,lib}
consume
binaries=$(consume --show-bin-path)
# SwiftPM can append -g after custom compiler flags. Remove debug data only from
# these staged replay executables, never from the SDK or Swift build products.
for proof in LocalProof RemoteProof DeviceProof; do
    cp "$binaries/$proof" "$client/bin/"
    if ((${#strip_debug[@]})); then
        "${strip_debug[@]}" "$client/bin/$proof"
    fi
done
cp "$installed/$library" "$client/lib/"
cp "$bindings/conformance/local-pty.tsv" "$bindings/swift/replay.sh" "$sdk/schema.json" "$client/"
"$PYTHON" -I "$root/scripts/native-sdk-baseline.py" seal "$out" --language swift
