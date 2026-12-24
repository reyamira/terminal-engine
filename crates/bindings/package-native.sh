#!/usr/bin/env bash
set -euo pipefail
binding_root="$(cd -P "$(dirname "$0")" && pwd)"
usage() {
    cat <<'HELP'
Usage: package-native.sh swift [--skip-build] [GENERATOR_OPTIONS...]
       package-native.sh kotlin [--compile-classes DIR | --classes DIR] [GENERATOR_OPTIONS...]
Generate a host-native Swift package or a Kotlin/JVM jar with its native library.
Generator options pass unchanged to generate-bindings.sh. No dependencies are downloaded.
Swift requires swift and Python 3.11+; Kotlin requires kotlinc, Python 3.11+, and JNA_JAR.
Swift packaging also requires readelf on Linux or otool on macOS.
Swift consumers add the emitted path as a local package dependency and use
.product(name: "TerminalEngine", package: "swift-package"). Import TerminalEngine.
Kotlin consumers add terminal-engine.jar and JNA to their classpath, plus the
Kotlin standard library. JNA loads the embedded host-native library automatically.
The source jar contains the generated Kotlin API. No publishing occurs.
The output directory also has the distribution archive of each language, with its version and target.
Packages target only this host OS and architecture, not iOS, Android, or universal macOS.
Keep the Swift package's lib directory with its sources for compilation.
On Linux, stage its native library beside the application binary or under ../lib.
Packages include BUILD.json and the notices for the linked components.
Each archive has a .sha256 file. Read notices/REDISTRIBUTION.txt before redistribution.
With --library, only a library inside an extracted native SDK keeps its source record.
Kotlin targets JVM 1.8 bytecode. JNA and Kotlin runtime requirements still apply.
SOURCE_DATE_EPOCH defaults to the ZIP epoch. Archives sort entries and normalize modes.
Reproduction requires identical generated bindings, native library and toolchains.
The Swift archive excludes build output. Rebuild after moving the package.
Swift builds the package by default. --skip-build skips this producer validation;
use it only when the consumer will build the extracted Swift archive.
--compile-classes only compiles the Kotlin API into a new DIR. --classes packages such a DIR
without kotlinc or JNA. Both calls need the same library and generator options.
HELP
}
case "${1:-}" in
    --help|-h) usage; exit 0 ;;
    swift|kotlin) language="$1"; shift ;;
    *) usage >&2; exit 2 ;;
esac
validate_swift=1
if [[ $language == swift && ${1:-} == --skip-build ]]; then
    validate_swift=0
    shift
fi
classes='' compile_only=0
if [[ $language == kotlin && ( ${1:-} == --compile-classes || ${1:-} == --classes ) ]]; then
    classes=${2:?missing class directory}
    if [[ $1 == --compile-classes ]]; then compile_only=1; mkdir "$classes"; fi
    classes=$(cd "$classes" && pwd)
    shift 2
fi
require() { command -v "$1" >/dev/null || { echo "Missing required tool: $1" >&2; exit 2; }; }
require "${PYTHON:-python3}"
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-315532800}"
export LC_ALL=C
umask 022
"${PYTHON:-python3}" -c 'import os; epoch = int(os.environ["SOURCE_DATE_EPOCH"]); assert 315532800 <= epoch <= 4354819198, "SOURCE_DATE_EPOCH must fit ZIP timestamps (1980 through 2107)"'
case "$language" in
    swift) require swift ;;
    kotlin)
        if [[ -z $classes ]] || ((compile_only)); then
            require kotlinc
            [[ -f "${JNA_JAR:-}" ]] || { echo 'Set JNA_JAR to an existing JNA runtime jar.' >&2; exit 2; }
            [[ "$JNA_JAR" == /* ]] || export JNA_JAR="$PWD/$JNA_JAR"
        fi
        ;;
esac
package_options=()
arguments=("$@")
for ((i = 0; i + 1 < $#; i++)); do
    case ${arguments[i]} in
        --library) package_options+=(--from "${arguments[i + 1]}") ;;
        --profile) package_options+=(--profile "${arguments[i + 1]}") ;;
    esac
done
generated="$("$binding_root/generate-bindings.sh" "$language" "$@")"
source="$generated/$language"
compile_classes() {
    local compiler=(kotlinc)
    if [[ ${TE_CI_KOTLIN_SINGLE:-0} == 1 ]]; then compiler+=(-J-XX:ActiveProcessorCount=1); fi
    "${compiler[@]}" -jvm-target 1.8 -classpath "$JNA_JAR" "$source/terminal_engine_bindings.kt" -d "$classes" >&2
}
if ((compile_only)); then
    compile_classes
    exit 0
fi
case "$(uname -s)" in
    Linux) library=libterminal_engine_bindings.so; os=linux ;;
    Darwin) library=libterminal_engine_bindings.dylib; os=darwin ;;
    *) echo 'Only Linux and macOS host packages are supported.' >&2; exit 2 ;;
esac
case "$(uname -m)" in
    x86_64) arch=x86-64; swift_arch=x86_64 ;;
    aarch64|arm64) arch=aarch64; swift_arch=arm64 ;;
    *) echo 'Only x86_64 and aarch64 host architectures are supported.' >&2; exit 2 ;;
esac
package="$generated/$language-package"
# Keep only Swift's build cache from an earlier package in this directory.
if [[ -d $package ]]; then find "$package" -mindepth 1 -maxdepth 1 ! -name .build -exec rm -rf {} +; fi
scripts=$(cd "$binding_root/../../scripts" && pwd)
"${PYTHON:-python3}" "$scripts/native_package.py" prepare "$source/$library" "$package" \
    ${package_options[@]+"${package_options[@]}"} >&2
case "$language" in
    swift)
        mkdir -p "$package/Sources/TerminalEngine" "$package/Sources/terminal_engine_bindingsFFI" "$package/lib"
        cp "$source/terminal_engine_bindings.swift" "$package/Sources/TerminalEngine/"
        swift_os=Linux
        [[ "$os" != darwin ]] || swift_os=macOS
        cat > "$package/Sources/TerminalEngine/HostCompatibility.swift" <<SWIFT
#if !os($swift_os) || !arch($swift_arch)
#error("This TerminalEngine package contains a $os-$arch native library; build a package for this target.")
#endif
SWIFT
        cp "$source/terminal_engine_bindingsFFI.h" "$package/Sources/terminal_engine_bindingsFFI/"
        cp "$source/terminal_engine_bindingsFFI.modulemap" "$package/Sources/terminal_engine_bindingsFFI/module.modulemap"
        link_name=terminal_engine_bindings
        if [[ "$os" == linux ]]; then
            require readelf
            library_file="$(readelf -d "$source/$library" | "${PYTHON:-python3}" -c '
import re, sys
match = re.search(r"\(SONAME\).*\[([^]]+)\]", sys.stdin.read())
print(match[1] if match else sys.argv[1])
' "$library")"
            [[ "$library_file" != */* ]] || { echo 'Swift packages require a basename ELF soname.' >&2; exit 2; }
            link_name=:$library_file
        else
            require otool
            install_name="$(otool -D "$source/$library" | sed -n '2s/^[[:space:]]*//p')"
            library_file=${install_name#@rpath/}
            [[ "$install_name" == @rpath/lib*.dylib && "$library_file" != */* ]] || {
                echo 'Swift packages require an @rpath basename Mach-O install name.' >&2; exit 2;
            }
            link_name=${library_file#lib}
            link_name=${link_name%.dylib}
        fi
        cp -L "$source/$library" "$package/lib/$library_file"
        runtime_path="\$ORIGIN:\$ORIGIN/../lib"
        [[ "$os" != darwin ]] || runtime_path="$package/lib"
        swift_platforms=''
        if [[ "$os" == darwin ]]; then
            minimum_macos="$("${PYTHON:-python3}" -c 'import platform; print(".".join(platform.mac_ver()[0].split(".")[:2]))')"
            swift_platforms="platforms: [.macOS(\"$minimum_macos\")],"
        fi
        cat > "$package/Package.swift" <<SWIFT
// swift-tools-version: 5.9
import PackageDescription
import Foundation
let nativeLibrary = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent("lib").path
let package = Package(
    name: "TerminalEngine",
    $swift_platforms
    products: [.library(name: "TerminalEngine", targets: ["TerminalEngine"])],
    targets: [
        .systemLibrary(name: "terminal_engine_bindingsFFI"),
        .target(name: "TerminalEngine", dependencies: ["terminal_engine_bindingsFFI"], linkerSettings: [
            .linkedLibrary("$link_name"),
            .unsafeFlags(["-L", nativeLibrary, "-Xlinker", "-rpath", "-Xlinker", "$runtime_path"]),
        ]),
    ]
)
SWIFT
        if ((validate_swift)); then
            swift build --package-path "$package" --configuration release >&2
        fi
        ;;
    kotlin)
        mkdir -p "$package/resources/$os-$arch" "$package/resources/META-INF/terminal-engine"
        cp -R "$package"/LICENSE-* "$package/BUILD.json" "$package/notices" \
            "$package/resources/META-INF/terminal-engine/"
        cp "$binding_root/kotlin/CONSUMING.txt" "$package/resources/META-INF/terminal-engine/"
        cp -L "$source/$library" "$package/resources/$os-$arch/$library"
        if [[ -z $classes ]]; then
            classes="$(mktemp -d "$generated/.kotlin-classes.XXXXXXXX")"
            trap 'rm -rf "$classes"' EXIT
            compile_classes
        fi
        ;;
esac
"${PYTHON:-python3}" - "$scripts" "$package" "$language" "$source" "$classes" <<'PYTHON'
import gzip
import json
import os
from pathlib import Path
import sys
import tarfile

scripts, package, language, source, classes = sys.argv[1:]
sys.dont_write_bytecode = True
sys.path.insert(0, scripts)
from native_package import write_checksum, write_zip

package, source = Path(package), Path(source)

def jar(path, roots):
    version = json.loads((package / "BUILD.json").read_text())["version"]
    entries = {"META-INF/MANIFEST.MF": (
        "Manifest-Version: 1.0\r\nImplementation-Title: terminal-engine\r\n"
        f"Implementation-Version: {version}\r\n\r\n").encode()}
    for root, prefix in roots:
        if root.is_file():
            entries[prefix] = root.read_bytes()
            continue
        for file in root.rglob("*"):
            if file.is_file():
                entries[prefix + file.relative_to(root).as_posix()] = file.read_bytes()
    write_zip(path, entries)
    write_checksum(path)

record = json.loads((package / "BUILD.json").read_text())
target = record["target"]
triple = (f'{target["architecture"]}-unknown-linux-gnu' if target["os"] == "linux"
          else f'{target["architecture"]}-apple-darwin')
distribution = f'terminal-engine-{language}-{record["version"]}-{triple}'
if language == "kotlin":
    archive_path = package.parent / f"{distribution}.jar"
    jar(archive_path, [(Path(classes), ""), (package / "resources", "")])
    # The package directory was emptied above, so this name is free.
    os.link(archive_path, package / "terminal-engine.jar")
    write_checksum(package / "terminal-engine.jar")
    jar(package / "terminal-engine-sources.jar", [
        (source / "terminal_engine_bindings.kt", "terminal_engine_bindings.kt"),
        (package / "resources/META-INF/terminal-engine", "META-INF/terminal-engine/"),
    ])
else:
    epoch = int(os.environ["SOURCE_DATE_EPOCH"])
    # Source-only bundle: never preserve absolute loader paths or build caches.
    archive_path = package.parent / f"{distribution}.tar.gz"
    with archive_path.open("wb") as output:
        with gzip.GzipFile(filename="", mode="wb", fileobj=output, mtime=0) as compressed:
            with tarfile.open(fileobj=compressed, mode="w|", format=tarfile.PAX_FORMAT) as archive:
                for file in sorted(package.rglob("*")):
                    relative = file.relative_to(package)
                    if relative.parts[0] in (".build", ".swiftpm") or not file.is_file():
                        continue
                    info = tarfile.TarInfo("swift-package/" + relative.as_posix())
                    info.size = file.stat().st_size
                    info.mode = 0o644
                    info.mtime = epoch
                    with file.open("rb") as content:
                        archive.addfile(info, content)
    write_checksum(archive_path)
PYTHON
printf '%s\n' "$package"
