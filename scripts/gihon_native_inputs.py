"""Declare the inputs of the seven native SDK packages for scripts/gihon_packages.py.

This module only holds data. The normal producers and hosted CI do not read it.
"""

from dataclasses import dataclass

# Gihon reads inputs only below the checkout. gihon_packages.py copies the installed SDK and the
# caller's files here for each command. These paths are part of the package identities.
INPUTS = "target/gihon-native"
SDK = f"{INPUTS}/sdk"
EXTERNAL = f"{INPUTS}/external"


@dataclass(frozen=True)
class Package:
    """Every input of one SDK package producer."""

    sources: tuple[str, ...]  # Exact files of this repository.
    sdk: tuple[str, ...]  # Files and directories of the installed native SDK, below SDK for the producer.
    # Gihon identifies each tool by its program bytes and by the output of this stable version command.
    tools: dict[str, tuple[str, ...]]
    command: tuple[str, ...]  # The normal producer. A new output directory follows.
    external: tuple[tuple[str, str], ...] = ()  # (Caller's variable with a path, name below EXTERNAL).


_SDK_FILES = ("BUILD.json", "LICENSE-APACHE", "LICENSE-MIT", "notices", "lib/libterminal_engine_interop.so.1")
_BASH = ("bash", "--version")
# The gzip bytes also depend on Python's zlib.
_PYTHON = ("python3", "-I", "-c", "import sys, zlib; print(sys.version, 'zlib', zlib.ZLIB_RUNTIME_VERSION)")
PACKAGES = {
    "c": Package(
        (*(f"crates/c/{name}" for name in (
            "Cargo.toml", "abi-contract.c", "abi-policy.json", "c-proof.c", "exports.map", "package.sh",
            "python-proof.py", "scenario.c", "scenario.h", "schema.json", "schema.py", "sdk-proof.c",
            "terminal-engine-interop.h")),
         "scripts/gihon-produce.sh", "scripts/native_package.py", "scripts/package_files.py",
         "scripts/release_versions.py"),
        (*_SDK_FILES, "include/terminal-engine-interop.h", "lib/pkgconfig/terminal-engine.pc", "schema.json"),
        # The compiled proofs also depend on the assembler, the linker and the system C library.
        {"as": ("as", "--version"), "bash": _BASH, "cc": ("cc", "-v"), "gzip": ("gzip", "--version"),
         "ld": ("ld", "--version"), "libc": ("ldd", "--version"), "python": _PYTHON,
         "readelf": ("readelf", "--version"), "tar": ("tar", "--version")},
        ("bash", "crates/c/package.sh", "--directory", "--prefix", SDK, "--out-dir")),
    "csharp": Package(
        ("crates/bindings/csharp/generate.py", "crates/bindings/csharp/package.sh",
         *(f"crates/bindings/csharp/package/{name}" for name in (
             "Errors.cs", "IEventListener.cs", "Native.cs", "SdkObject.cs", "TerminalEngine.csproj",
             "WireReader.cs", "WireWriter.cs")),
         "crates/c/Cargo.toml", "crates/c/schema.json", "crates/c/schema.py",
         "scripts/gihon-produce.sh", "scripts/native_package.py", "scripts/package_files.py"),
        (*_SDK_FILES, "lib/pkgconfig/terminal-engine.pc"),
        {"bash": _BASH, "dotnet": ("dotnet", "--version"), "python": _PYTHON},
        ("bash", "crates/bindings/csharp/package.sh", SDK)),
    "go": Package(
        ("crates/bindings/LICENSE-APACHE", "crates/bindings/LICENSE-MIT",
         *(f"crates/bindings/go/{name}" for name in (
             "bridge.c", "bridge.h", "generate.py", "native.go", "native_test.go", "package.py", "wire.go")),
         "scripts/gihon-produce.sh"),
        (*_SDK_FILES, "include", "schema.json"),
        # Without files, gofmt formats its empty input. It has no version command.
        {"bash": _BASH, "gofmt": ("gofmt",), "python": _PYTHON},
        ("python3", "-I", "crates/bindings/go/package.py", SDK)),
    "kotlin": Package(
        ("crates/bindings/generate-bindings.sh", "crates/bindings/package-native.sh",
         *(f"crates/bindings/kotlin/{name}" for name in ("CONSUMING.txt", "generate.py", "runtime.kt")),
         "crates/c/Cargo.toml", "crates/c/schema.json", "crates/c/schema.py", "crates/c/terminal-engine-interop.h",
         "scripts/gihon-produce.sh", "scripts/native-client-cache.sh",
         "scripts/native_package.py", "scripts/package_files.py"),
        (*_SDK_FILES, "lib/pkgconfig/terminal-engine.pc"),
        {"bash": _BASH, "java": ("java", "-version"), "kotlinc": ("kotlinc", "-version"), "python": _PYTHON},
        ("env", f"JNA_JAR={EXTERNAL}/jna.jar", "bash", "crates/bindings/package-native.sh", "kotlin", "--directory",
         "--library", f"{SDK}/lib/libterminal_engine_interop.so.1", "--out-dir"),
        (("JNA_JAR", "jna.jar"),)),
    "python": Package(
        ("crates/bindings/conformance/local-pty.tsv", "crates/bindings/generate-bindings.sh",
         "crates/bindings/package-python.sh",
         *(f"crates/bindings/python/{name}.py" for name in (
             "applications", "bulk-buffer-proof", "conformance", "contracts", "generate", "native", "parity",
             "prepare-package", "proof", "reference", "runtime", "verify-wheel")),
         "crates/c/Cargo.toml", "crates/c/abi-policy.json", "crates/c/schema.json", "crates/c/schema.py",
         "scripts/gihon-produce.sh", "scripts/native_package.py", "scripts/package_files.py",
         "scripts/release_versions.py"),
        # The producer checks SHA256SUMS, which covers the complete SDK.
        ("BUILD.json", "LICENSE-APACHE", "LICENSE-MIT", "SHA256SUMS", "bin", "examples", "include", "lib",
         "notices", "schema.json"),
        {"bash": _BASH,
         "python": ("python3", "-I", "-c",
                    "import sys, zlib; from importlib.metadata import version; "
                    "print(sys.version, 'zlib', zlib.ZLIB_RUNTIME_VERSION, *(f'{name}=={version(name)}' for name in "
                    "('build', 'packaging', 'pyproject_hooks', 'setuptools', 'wheel')))")},
        ("bash", "crates/bindings/package-python.sh", "--directory",
         "--library", f"{SDK}/lib/libterminal_engine_interop.so.1", "--wheel-dir")),
    "swift": Package(
        ("crates/bindings/generate-bindings.sh", "crates/bindings/package-native.sh",
         "crates/bindings/swift/generate.py", "crates/bindings/swift/runtime.swift",
         "crates/c/Cargo.toml", "crates/c/schema.json", "crates/c/schema.py", "crates/c/terminal-engine-interop.h",
         "scripts/gihon-produce.sh", "scripts/native_package.py", "scripts/package_files.py"),
        (*_SDK_FILES, "lib/pkgconfig/terminal-engine.pc"),
        {"bash": _BASH, "python": _PYTHON, "readelf": ("readelf", "--version"), "swift": ("swift", "--version")},
        ("bash", "crates/bindings/package-native.sh", "swift", "--directory",
         "--library", f"{SDK}/lib/libterminal_engine_interop.so.1", "--out-dir")),
    "typescript": Package(
        (*(f"crates/bindings/typescript/{name}" for name in (
             "build-native.mjs", "cli.cjs", "generate.mjs", "native-linkage.mjs", "native-target.mjs",
             "native/bridge.cc", "native/exports.map", "package.json", "package.mjs", "package.sh",
             "src/index.ts", "src/lifecycle.ts", "src/platform.ts", "src/runtime.ts", "targets.json", "tsconfig.json")),
         "crates/c/Cargo.toml", "crates/native/libghostty-vt-sys/native/compiler-paths.sh",
         "scripts/gihon-produce.sh", "scripts/native-build-env.sh",
         "scripts/native-client-cache.sh", "scripts/native_package.py", "scripts/package_files.py"),
        (*_SDK_FILES, "include", "lib/pkgconfig/terminal-engine.pc", "schema.json"),
        # The compiled bridge also depends on the assembler, the linker and the system C library.
        {"as": ("as", "--version"), "bash": _BASH, "cxx": ("c++", "-v"), "ld": ("ld", "--version"),
         "libc": ("ldd", "--version"), "node": ("node", "-p", "JSON.stringify(process.versions)"),
         "npm": ("npm", "--version"), "python": _PYTHON, "readelf": ("readelf", "--version")},
        ("env", f"TE_NODE_DEPENDENCIES={EXTERNAL}/npm", "bash", "crates/bindings/typescript/package.sh", "--bundle", SDK),
        (("TE_NODE_DEPENDENCIES", "npm"),)),
}
