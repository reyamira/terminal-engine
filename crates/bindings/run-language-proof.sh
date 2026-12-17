#!/usr/bin/env bash
set -euo pipefail
binding_root="$(cd -P "$(dirname "$0")" && pwd)"
usage() {
    cat <<'HELP'
Usage: run-language-proof.sh python|swift|kotlin [GENERATOR_OPTIONS...]
Run packaged native clients against a real local PTY. --remote also runs a private
direct-host integration with typed input, receipts, semantic watches and permissions.
Swift requires swift and swiftc. Kotlin requires kotlinc, java, jar, and JNA_JAR.
No dependency is downloaded. Proofs require /bin/sh and POSIX PTYs.
GENERATOR_OPTIONS include --library FILE, --out-dir DIR, and --profile debug|release.
--remote passes through to generation and requires Cargo to build the host fixture.
HELP
}
case "${1:-}" in
    --help|-h) usage; exit 0 ;;
    python|swift|kotlin) language="$1"; shift ;;
    *) usage >&2; exit 2 ;;
esac
require() { command -v "$1" >/dev/null || { echo "Missing required tool: $1" >&2; exit 2; }; }
case "$language" in
    python) require python3 ;;
    swift) require swift; require swiftc ;;
    kotlin)
        require kotlinc
        require java
        require jar
        [[ -f "${JNA_JAR:-}" ]] || { echo "Set JNA_JAR to an existing JNA runtime jar required by UniFFI Kotlin." >&2; exit 2; }
        [[ "$JNA_JAR" == /* ]] || export JNA_JAR="$PWD/$JNA_JAR"
        ;;
esac
remote=false
for argument in "$@"; do [[ "$argument" != --remote ]] || remote=true; done
if [[ "$language" == python ]]; then
    generated="$("$binding_root/generate-bindings.sh" "$language" "$@")"
    destination="$generated/$language"
else
    destination="$("$binding_root/package-native.sh" "$language" "$@")"
fi
run_remote() {
    workspace="$(cd "$binding_root/../.." && pwd)"
    export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$workspace/target/graphics}"
    if [[ -z "${GHOSTTY_SOURCE_ARCHIVE:-}" && -f "$workspace/target/sources/ghostty.tar.gz" ]]; then
        export GHOSTTY_SOURCE_ARCHIVE="$workspace/target/sources/ghostty.tar.gz"
    fi
    if [[ -z "${GHOSTTY_ZIG_SYSTEM_DIR:-}" && -d "$workspace/target/sources/deps" ]]; then
        export GHOSTTY_ZIG_SYSTEM_DIR="$workspace/target/sources/deps"
    fi
    cargo build --release --manifest-path "$binding_root/Cargo.toml" --features remote,bindgen --example remote_python
    # Do not inherit Cargo's loader paths into the foreign client.
    "$CARGO_TARGET_DIR/release/examples/remote_python" "$@"
}
case "$language" in
    python)
        PYTHONPATH="$destination${PYTHONPATH:+:$PYTHONPATH}" python3 "$binding_root/python/proof.py"
        PYTHONPATH="$destination${PYTHONPATH:+:$PYTHONPATH}" python3 "$binding_root/python/contracts.py"
        ;;
    swift)
        reference="$destination-reference"
        mkdir -p "$reference/Sources/LocalProof" "$reference/Sources/RemoteProof"
        cp "$binding_root/swift/proof.swift" "$reference/Sources/LocalProof/proof.swift"
        cp "$binding_root/swift/remote-proof.swift" "$reference/Sources/RemoteProof/proof.swift"
        cat > "$reference/Package.swift" <<'SWIFT'
// swift-tools-version: 5.9
import PackageDescription
let package = Package(
    name: "TerminalEngineReference",
    dependencies: [.package(path: "../swift-package")],
    targets: [
        .executableTarget(name: "LocalProof", dependencies: [.product(name: "TerminalEngine", package: "swift-package")]),
        .executableTarget(name: "RemoteProof", dependencies: [.product(name: "TerminalEngine", package: "swift-package")]),
    ]
)
SWIFT
        swift build --package-path "$reference" --configuration release --product LocalProof >&2
        binary_dir="$(swift build --package-path "$reference" --configuration release --show-bin-path)"
        "$binary_dir/LocalProof"
        if $remote; then
            swift build --package-path "$reference" --configuration release --product RemoteProof >&2
            run_remote "$binary_dir/RemoteProof"
        fi
        ;;
    kotlin)
        classpath="$destination/terminal-engine.jar:$JNA_JAR"
        kotlinc -classpath "$classpath" "$binding_root/kotlin/proof.kt" \
            -include-runtime -d "$destination/proof.jar"
        java -cp "$destination/proof.jar:$classpath" ProofKt
        if $remote; then
            kotlinc -classpath "$classpath" "$binding_root/kotlin/remote-proof.kt" \
                -include-runtime -d "$destination/remote-proof.jar"
            run_remote java -cp "$destination/remote-proof.jar:$classpath" RemoteProof
        fi
        ;;
esac
