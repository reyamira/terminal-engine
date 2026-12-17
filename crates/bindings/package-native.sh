#!/usr/bin/env bash
set -euo pipefail
binding_root="$(cd -P "$(dirname "$0")" && pwd)"
usage() {
    cat <<'HELP'
Usage: package-native.sh swift|kotlin [GENERATOR_OPTIONS...]
Generate a host-native Swift package or a Kotlin/JVM jar with its native library.
Options pass unchanged to generate-bindings.sh. No dependencies are downloaded.
Swift requires swift; Kotlin requires kotlinc, jar, and JNA_JAR.
Swift consumers add the emitted path as a local package dependency and use
.product(name: "TerminalEngine", package: "swift-package"). Import TerminalEngine.
Kotlin consumers add terminal-engine.jar and JNA to their classpath, plus the
Kotlin standard library. JNA loads the embedded host-native library automatically.
The source jar contains the generated Kotlin API. No publishing occurs.
Packages target only this host OS and architecture, not iOS, Android, or universal macOS.
Keep the Swift package's lib directory with its sources when moving the package.
HELP
}
case "${1:-}" in
    --help|-h) usage; exit 0 ;;
    swift|kotlin) language="$1"; shift ;;
    *) usage >&2; exit 2 ;;
esac
require() { command -v "$1" >/dev/null || { echo "Missing required tool: $1" >&2; exit 2; }; }
case "$language" in
    swift) require swift ;;
    kotlin)
        require kotlinc; require jar
        [[ -f "${JNA_JAR:-}" ]] || { echo 'Set JNA_JAR to an existing JNA runtime jar.' >&2; exit 2; }
        [[ "$JNA_JAR" == /* ]] || export JNA_JAR="$PWD/$JNA_JAR"
        ;;
esac
generated="$("$binding_root/generate-bindings.sh" "$language" "$@")"
source="$generated/$language"
case "$(uname -s)" in
    Linux) library=libterminal_engine_bindings.so; os=linux ;;
    Darwin) library=libterminal_engine_bindings.dylib; os=darwin ;;
    *) echo 'Only Linux and macOS host packages are supported.' >&2; exit 2 ;;
esac
case "$language" in
    swift)
        package="$generated/swift-package"
        mkdir -p "$package/Sources/TerminalEngine" "$package/Sources/terminal_engine_bindingsFFI" "$package/lib"
        cp "$source/terminal_engine_bindings.swift" "$package/Sources/TerminalEngine/"
        cp "$source/terminal_engine_bindingsFFI.h" "$package/Sources/terminal_engine_bindingsFFI/"
        cp "$source/terminal_engine_bindingsFFI.modulemap" "$package/Sources/terminal_engine_bindingsFFI/module.modulemap"
        cp -L "$source/$library" "$package/lib/$library"
        cat > "$package/Package.swift" <<'SWIFT'
// swift-tools-version: 5.9
import PackageDescription
import Foundation
let nativeLibrary = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent("lib").path
let package = Package(
    name: "TerminalEngine",
    products: [.library(name: "TerminalEngine", type: .dynamic, targets: ["TerminalEngine"])],
    targets: [
        .systemLibrary(name: "terminal_engine_bindingsFFI"),
        .target(name: "TerminalEngine", dependencies: ["terminal_engine_bindingsFFI"], linkerSettings: [
            .linkedLibrary("terminal_engine_bindings"),
            .unsafeFlags(["-L", nativeLibrary, "-Xlinker", "-rpath", "-Xlinker", nativeLibrary]),
        ]),
    ]
)
SWIFT
        swift build --package-path "$package" --configuration release >&2
        ;;
    kotlin)
        package="$generated/kotlin-package"
        case "$(uname -m)" in
            x86_64) arch=x86-64 ;;
            aarch64|arm64) arch=aarch64 ;;
            *) echo 'Unsupported JNA host architecture.' >&2; exit 2 ;;
        esac
        mkdir -p "$package/resources/$os-$arch"
        cp -L "$source/$library" "$package/resources/$os-$arch/$library"
        kotlinc -classpath "$JNA_JAR" "$source/uniffi/terminal_engine_bindings/terminal_engine_bindings.kt" -d "$package/terminal-engine.jar" >&2
        jar uf "$package/terminal-engine.jar" -C "$package/resources" .
        jar cf "$package/terminal-engine-sources.jar" -C "$source" uniffi
        ;;
esac
printf '%s\n' "$package"
