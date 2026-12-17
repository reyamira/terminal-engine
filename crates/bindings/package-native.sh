#!/usr/bin/env bash
set -euo pipefail
binding_root="$(cd -P "$(dirname "$0")" && pwd)"
usage() {
    cat <<'HELP'
Usage: package-native.sh swift|kotlin [GENERATOR_OPTIONS...]
Generate a host-native Swift package or a Kotlin/JVM jar with its native library.
Options pass unchanged to generate-bindings.sh. No dependencies are downloaded.
Swift requires swift and Python 3.10+; Kotlin requires kotlinc, Python 3.10+, and JNA_JAR.
Swift consumers add the emitted path as a local package dependency and use
.product(name: "TerminalEngine", package: "swift-package"). Import TerminalEngine.
Kotlin consumers add terminal-engine.jar and JNA to their classpath, plus the
Kotlin standard library. JNA loads the embedded host-native library automatically.
The source jar contains the generated Kotlin API. No publishing occurs.
Packages target only this host OS and architecture, not iOS, Android, or universal macOS.
Keep the Swift package's lib directory with its sources when moving the package.
Packages include project, native and resource notices plus the Cargo license inventory.
Review notices/REDISTRIBUTION.txt before redistribution; this is not license approval.
Kotlin targets JVM 1.8 bytecode. JNA and Kotlin runtime requirements still apply.
SOURCE_DATE_EPOCH defaults to the ZIP epoch. Archives sort entries and normalize modes.
Reproduction requires identical generated bindings, native library and toolchains.
The Swift archive excludes build output. Rebuild after moving the package.
HELP
}
case "${1:-}" in
    --help|-h) usage; exit 0 ;;
    swift|kotlin) language="$1"; shift ;;
    *) usage >&2; exit 2 ;;
esac
require() { command -v "$1" >/dev/null || { echo "Missing required tool: $1" >&2; exit 2; }; }
require "${PYTHON:-python3}"
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-315532800}"
export LC_ALL=C
umask 022
"${PYTHON:-python3}" -c 'import os; epoch = int(os.environ["SOURCE_DATE_EPOCH"]); assert 315532800 <= epoch <= 4354819198, "SOURCE_DATE_EPOCH must fit ZIP timestamps (1980 through 2107)"'
case "$language" in
    swift) require swift ;;
    kotlin)
        require kotlinc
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
case "$(uname -m)" in
    x86_64) arch=x86-64; swift_arch=x86_64 ;;
    aarch64|arm64) arch=aarch64; swift_arch=arm64 ;;
    *) echo 'Only x86_64 and aarch64 host architectures are supported.' >&2; exit 2 ;;
esac
package="$generated/$language-package"
"${PYTHON:-python3}" "$binding_root/python/prepare-package.py" --native "$language" "$source" "$package" >&2
case "$language" in
    swift)
        package="$generated/swift-package"
        rm -rf "$package/lib"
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
        cp -L "$source/$library" "$package/lib/$library"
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
        rm -rf "$package/resources"
        mkdir -p "$package/resources/$os-$arch"
        cp "$package/native-target.json" "$package/resources/"
        mkdir -p "$package/resources/META-INF/terminal-engine"
        cp "$package"/LICENSE-* "$package/resources/META-INF/terminal-engine/"
        rm -rf "$package/resources/META-INF/terminal-engine/notices"
        cp -R "$package/notices" "$package/resources/META-INF/terminal-engine/"
        cp -L "$source/$library" "$package/resources/$os-$arch/$library"
        classes="$(mktemp -d "$generated/.kotlin-classes.XXXXXXXX")"
        trap 'rm -rf "$classes"' EXIT
        kotlinc -jvm-target 1.8 -classpath "$JNA_JAR" "$source/uniffi/terminal_engine_bindings/terminal_engine_bindings.kt" -d "$classes" >&2
        ;;
esac
"${PYTHON:-python3}" - "$package" "$language" "$source" "${classes:-}" <<'PYTHON'
import gzip
import os
from pathlib import Path
import sys
import tarfile
import time
import zipfile

package, language, source, classes = sys.argv[1:]
package, source = Path(package), Path(source)
epoch = int(os.environ["SOURCE_DATE_EPOCH"])
if not 315532800 <= epoch <= 4354819198:
    raise SystemExit("SOURCE_DATE_EPOCH must fit ZIP timestamps (1980 through 2107)")
timestamp = time.gmtime(epoch)[:6]

def jar(path, roots):
    entries = {"META-INF/MANIFEST.MF": b"Manifest-Version: 1.0\r\n\r\n"}
    for root, prefix in roots:
        for file in sorted(root.rglob("*")):
            if file.is_file():
                entries[prefix + file.relative_to(root).as_posix()] = file
    with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        for name, file in sorted(entries.items()):
            entry = zipfile.ZipInfo(name, timestamp)
            entry.create_system = 3
            entry.external_attr = 0o100644 << 16
            entry.compress_type = zipfile.ZIP_DEFLATED
            data = file if isinstance(file, bytes) else file.read_bytes()
            archive.writestr(entry, data, compresslevel=9)

if language == "kotlin":
    jar(package / "terminal-engine.jar", [(Path(classes), ""), (package / "resources", "")])
    jar(package / "terminal-engine-sources.jar", [
        (source / "uniffi", "uniffi/"),
        (package / "resources/META-INF/terminal-engine", "META-INF/terminal-engine/"),
    ])
else:
    # Source-only bundle: never preserve absolute loader paths or build caches.
    archive_path = package.parent / "swift-package.tar.gz"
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
PYTHON
printf '%s\n' "$package"
