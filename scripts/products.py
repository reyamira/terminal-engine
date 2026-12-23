#!/usr/bin/env python3
"""Declare the products of this repository: their sources, checks and release files.

CI selection, source archives, version updates and release validation read these
declarations. This module only holds data. It never builds, downloads or reads files.

`clients` prints the language clients of the SDK gate, one per line.
`package-name LANGUAGE VERSION` prints the file name of a new SDK distribution.
"""

import argparse
from dataclasses import dataclass
from fnmatch import fnmatchcase

TARGET = "x86_64-unknown-linux-gnu"

# Cargo packages with their own lockfile, outside the root workspace.
# The first group carries the engine version. The second group holds tools and examples.
VERSIONED_CONSUMERS = ("crates/c", "crates/wasm", "crates/wasm/host")
CONSUMERS = (*VERSIONED_CONSUMERS, "scripts/iroh-lab", "scripts/patchbay", "fuzz", "examples/gpu-terminal")

# Every client that the SDK gate installs, checks and saves in a baseline. A saved
# baseline names its clients with these words, so a new package name does not change them.
CLIENTS = ("c", "csharp", "go", "kotlin", "python", "swift", "typescript")


@dataclass(frozen=True)
class Distribution:
    """One released SDK package for Linux x86_64 glibc."""

    archive: str  # File name with {version} and {target}.
    identity: str  # The name that the package's own manifest must declare.
    library: str  # The bundled native library.
    metadata: str = ""  # The directory of BUILD.json, licenses and notices.


# The C SDK archive and the Python wheel have their own producers and validators.
DISTRIBUTIONS = {
    "swift": Distribution(
        "terminal-engine-swift-{version}-{target}.tar.gz", "TerminalEngine",
        "swift-package/lib/libterminal_engine_interop.so.1", "swift-package/"),
    "kotlin": Distribution(
        "terminal-engine-kotlin-{version}-{target}.jar", "terminal-engine",
        "linux-x86-64/libterminal_engine_bindings.so", "META-INF/terminal-engine/"),
    # This archive bundles its native files. The registry package terminal-engine-node-VERSION.tgz
    # has the same npm name but selects a platform package, so the file names must differ.
    "typescript": Distribution(
        "terminal-engine-node-{version}-{target}.tgz", "@terminal-engine/node",
        "package/native/libterminal_engine_interop.so.1", "package/"),
    "go": Distribution(
        "terminal-engine-go-{version}-{target}.tar.gz", "github.com/reyamira/terminal-engine/sdk/go",
        "terminal-engine-go/lib/libterminal_engine_interop.so.1", "terminal-engine-go/"),
    "csharp": Distribution(
        "TerminalEngine.{version}.nupkg", "TerminalEngine",
        "runtimes/linux-x64/native/libterminal_engine_interop.so"),
}
# Signed releases never change. These identities are only for reading them.
HISTORICAL_DISTRIBUTIONS = {
    ("typescript", "1.7.0"): Distribution(
        "terminal-engine-native-{version}.tgz", "@terminal-engine/native",
        "package/native/libterminal_engine_interop.so.1", "package/"),
}


def package_name(language, version):
    return DISTRIBUTIONS[language].archive.format(version=version, target=TARGET)


@dataclass(frozen=True)
class Package:
    """Every input of one SDK package producer, for optional reuse with scripts/gihon_packages.py."""

    sources: tuple[str, ...]  # Exact files of this repository.
    sdk: tuple[str, ...]  # Files and directories of the installed native SDK, under sdk/ for the producer.
    tools: tuple[tuple[str, ...], ...]  # Commands that print a version. A bare name has no such command.
    command: tuple[str, ...]  # The normal producer. A new output directory follows.
    external: tuple[tuple[str, str], ...] = ()  # (Caller's variable with a path, name for the producer).


# The private Gihon revision whose command line and store format this repository supports.
GIHON_REVISION = "cbcb27cf46088ef958f292f9e04c96358fc3f9e5"
_SDK_FILES = ("BUILD.json", "LICENSE-APACHE", "LICENSE-MIT", "notices", "lib/libterminal_engine_interop.so.1")
# The gzip bytes also depend on Python's zlib.
_PYTHON = ("python3", "-I", "-c", "import sys, zlib; print(sys.version, 'zlib', zlib.ZLIB_RUNTIME_VERSION)")
PACKAGES = {
    "c": Package(
        (*(f"crates/c/{name}" for name in (
            "Cargo.toml", "abi-contract.c", "abi-policy.json", "c-proof.c", "exports.map", "package.sh",
            "python-proof.py", "scenario.c", "scenario.h", "schema.json", "schema.py", "sdk-proof.c",
            "terminal-engine-interop.h")),
         "scripts/browser_package.py", "scripts/gihon-produce.sh", "scripts/native_package.py",
         "scripts/release_versions.py"),
        (*_SDK_FILES, "include/terminal-engine-interop.h", "lib/pkgconfig/terminal-engine.pc", "schema.json"),
        (("as", "--version"), ("bash", "--version"), ("cc", "-v"), ("gzip", "--version"), ("ld", "--version"),
         _PYTHON, ("readelf", "--version"), ("tar", "--version")),
        ("bash", "crates/c/package.sh", "--directory", "--prefix", "sdk", "--out-dir")),
    "csharp": Package(
        ("crates/bindings/csharp/generate.py", "crates/bindings/csharp/package.sh",
         *(f"crates/bindings/csharp/package/{name}" for name in (
             "Errors.cs", "IEventListener.cs", "Native.cs", "SdkObject.cs", "TerminalEngine.csproj",
             "WireReader.cs", "WireWriter.cs")),
         "crates/c/Cargo.toml", "crates/c/schema.json", "crates/c/schema.py",
         "scripts/browser_package.py", "scripts/gihon-produce.sh", "scripts/native_package.py"),
        (*_SDK_FILES, "lib/pkgconfig/terminal-engine.pc"),
        (("bash", "--version"), _PYTHON, ("dotnet", "--version")),
        ("bash", "crates/bindings/csharp/package.sh", "sdk")),
    "go": Package(
        ("crates/bindings/LICENSE-APACHE", "crates/bindings/LICENSE-MIT",
         *(f"crates/bindings/go/{name}" for name in (
             "bridge.c", "bridge.h", "generate.py", "native.go", "native_test.go", "package.py", "wire.go")),
         "scripts/gihon-produce.sh"),
        (*_SDK_FILES, "include", "schema.json"),
        (("bash", "--version"), _PYTHON, ("gofmt",)),
        ("python3", "-I", "crates/bindings/go/package.py", "sdk")),
    "kotlin": Package(
        ("crates/bindings/generate-bindings.sh", "crates/bindings/package-native.sh",
         *(f"crates/bindings/kotlin/{name}" for name in ("CONSUMING.txt", "generate.py", "runtime.kt")),
         "crates/c/Cargo.toml", "crates/c/schema.json", "crates/c/schema.py", "crates/c/terminal-engine-interop.h",
         "scripts/browser_package.py", "scripts/gihon-produce.sh", "scripts/native-client-cache.sh",
         "scripts/native_package.py"),
        (*_SDK_FILES, "lib/pkgconfig/terminal-engine.pc"),
        (("bash", "--version"), _PYTHON, ("java", "-version"), ("kotlinc", "-version")),
        ("env", "JNA_JAR=external/jna.jar", "bash", "crates/bindings/package-native.sh", "kotlin", "--directory",
         "--library", "sdk/lib/libterminal_engine_interop.so.1", "--out-dir"),
        (("JNA_JAR", "external/jna.jar"),)),
    "python": Package(
        ("crates/bindings/conformance/local-pty.tsv", "crates/bindings/generate-bindings.sh",
         "crates/bindings/package-python.sh",
         *(f"crates/bindings/python/{name}.py" for name in (
             "applications", "bulk-buffer-proof", "conformance", "contracts", "generate", "native", "parity",
             "prepare-package", "proof", "reference", "runtime", "verify-wheel")),
         "crates/c/Cargo.toml", "crates/c/abi-policy.json", "crates/c/schema.json", "crates/c/schema.py",
         "scripts/browser_package.py", "scripts/gihon-produce.sh", "scripts/native_package.py",
         "scripts/release_versions.py"),
        # The producer checks SHA256SUMS, which covers the complete SDK.
        ("BUILD.json", "LICENSE-APACHE", "LICENSE-MIT", "SHA256SUMS", "bin", "examples", "include", "lib",
         "notices", "schema.json"),
        (("bash", "--version"),
         ("python3", "-I", "-c",
          "import sys, zlib; from importlib.metadata import version; "
          "print(sys.version, 'zlib', zlib.ZLIB_RUNTIME_VERSION, *(f'{name}=={version(name)}' for name in "
          "('build', 'packaging', 'pyproject_hooks', 'setuptools', 'wheel')))")),
        ("bash", "crates/bindings/package-python.sh", "--directory",
         "--library", "sdk/lib/libterminal_engine_interop.so.1", "--wheel-dir")),
    "swift": Package(
        ("crates/bindings/generate-bindings.sh", "crates/bindings/package-native.sh",
         "crates/bindings/swift/generate.py", "crates/bindings/swift/runtime.swift",
         "crates/c/Cargo.toml", "crates/c/schema.json", "crates/c/schema.py", "crates/c/terminal-engine-interop.h",
         "scripts/browser_package.py", "scripts/gihon-produce.sh", "scripts/native_package.py"),
        (*_SDK_FILES, "lib/pkgconfig/terminal-engine.pc"),
        (("bash", "--version"), _PYTHON, ("readelf", "--version"), ("swift", "--version")),
        ("bash", "crates/bindings/package-native.sh", "swift", "--directory",
         "--library", "sdk/lib/libterminal_engine_interop.so.1", "--out-dir")),
    "typescript": Package(
        (*(f"crates/bindings/typescript/{name}" for name in (
             "build-native.mjs", "cli.cjs", "generate.mjs", "native-linkage.mjs", "native-target.mjs",
             "native/bridge.cc", "native/exports.map", "package.json", "package.mjs", "package.sh",
             "src/index.ts", "src/lifecycle.ts", "src/platform.ts", "src/runtime.ts", "targets.json", "tsconfig.json")),
         "crates/c/Cargo.toml", "crates/native/libghostty-vt-sys/native/compiler-paths.sh",
         "scripts/browser_package.py", "scripts/gihon-produce.sh", "scripts/native-build-env.sh",
         "scripts/native-client-cache.sh", "scripts/native_package.py"),
        (*_SDK_FILES, "include", "lib/pkgconfig/terminal-engine.pc", "schema.json"),
        # The compiled bridge also depends on the linker and the system C library.
        (("bash", "--version"), _PYTHON, ("c++", "--version"), ("ld", "--version"), ("ldd", "--version"),
         ("node", "-p", "JSON.stringify(process.versions)"), ("npm", "--version"), ("readelf", "--version")),
        ("env", "TE_NODE_DEPENDENCIES=external/npm", "bash", "crates/bindings/typescript/package.sh", "--bundle", "sdk"),
        (("TE_NODE_DEPENDENCIES", "external/npm"),)),
}


# Actions artifact names. A commit or a run attempt follows each prefix.
BASELINE_ARTIFACT = "native-sdk-baseline-linux-x86_64-glibc-"
SDK_ARTIFACT = "native-sdk-package-linux-x86_64-glibc-"
ATTESTATION_ARTIFACT = "native-sdk-attestations-linux-x86_64-glibc-"

# Each of these steps runs only if its job used a cache that only the PR wrote.
PR_VT_STEP = "Note a VT build cached only by this PR"
PR_SDK_STEP = "Restore PR SDK compiler cache"


@dataclass(frozen=True)
class Check:
    """One CI check. Without a job, it runs in the plan job every time."""

    job: str = ""  # The exact Actions job name. A later run of the same PR can reuse its success.
    scopes: str = ""  # The job runs only selected checks. This step prefix precedes their names.
    pr_caches: tuple[str, ...] = ()
    artifact: str = ""  # Reuse also needs this artifact, followed by the tested commit.

    @property
    def uses_vt(self):
        return PR_VT_STEP in self.pr_caches


_CONTRACT = Check("contracts / Selected engine, remote, binding and operation contracts",
                  scopes="Run the selected contracts: ", pr_caches=(PR_VT_STEP,))
_BROWSER = Check("Selected WASM and browser host checks", scopes="Run the selected browser checks: ")
CONTRACTS = frozenset({"core", "remote", "bindings", "operations"})
BROWSER_SCOPES = frozenset({"wasm", "host"})
CHECKS = {
    **dict.fromkeys(CONTRACTS, _CONTRACT),
    **dict.fromkeys(BROWSER_SCOPES, _BROWSER),
    "source": Check("portable / Independent source consumer"),
    "gpu": Check("gpu / vulkan / native compile and link", pr_caches=(PR_VT_STEP,)),
    # The seven installed SDKs, including the Node package, its CLI and its consumers.
    "clients": Check("native / Seven installed SDKs / Linux x86_64 glibc",
                     pr_caches=(PR_VT_STEP, PR_SDK_STEP), artifact=BASELINE_ARTIFACT),
    # Plan job: npm and Cargo metadata of the browser packages, without a build.
    "browser": Check(),
    "privacy": Check(),
    "release": Check(),
}
ROUTINE = frozenset(CHECKS)
REUSABLE = frozenset(name for name, check in CHECKS.items() if check.job)


@dataclass(frozen=True)
class Area:
    """Tracked paths with one owner.

    A path is exact, a directory with a final "/", or a pattern whose "*" also matches "/".
    `checks` run when the area changes. `outdates` names other jobs that compile or run
    the area: a change does not select them, but it prevents reuse of their old results.
    """

    paths: tuple[str, ...]
    checks: frozenset[str]
    outdates: frozenset[str] = frozenset()

    def owns(self, path):
        return any(path.startswith(owned) if owned.endswith("/") else fnmatchcase(path, owned)
                   for owned in self.paths)


def _area(checks, *paths, outdates=()):
    return Area(paths, frozenset(checks), frozenset(outdates))


# The first match owns a path. List an exception before its directory.
AREAS = (
    _area((), "docs/", "website/", "README.md", ".gitignore"),

    # CI configuration that every job depends on.
    _area(ROUTINE, "scripts/products.py", "scripts/ci.py", "scripts/ci_evidence.py", "scripts/test-ci.py",
          "scripts/ci-vt.py", "scripts/install-vt.sh"),

    # Tools with exactly known users. The release check is scripts/test-release-tools.py in the
    # plan job. No PR build runs the release driver, its trust checks or the local producers.
    _area({"release"},
          ".github/workflows/sign-local.yml",
          "scripts/release.py", "scripts/hosted_release.py", "scripts/local_release.py", "scripts/ci-local.py",
          "scripts/local_handoff.py", "scripts/verify_local_release.py",
          "scripts/local_browser.py", "scripts/local-browser.sh",
          "scripts/local_native_inputs.py", "scripts/local_native_source.py", "scripts/local-native.sh",
          "scripts/local-native-container.sh", "scripts/local-native.Dockerfile",
          "scripts/check-release.sh", "scripts/check-api.py", "scripts/check-api-test.py",
          "scripts/api_surface.py", "scripts/prepare-registry.sh", "scripts/check-path-reproducibility.py",
          "scripts/package-tools.sh", "scripts/install-native-sdk.sh", "scripts/test-release-tools.py",
          "scripts/gihon_packages.py", "scripts/gihon-produce.sh"),
    # The hosted source job and the local release run the same package and consumer check.
    _area({"source"}, "scripts/check-source-consumer.sh", "scripts/package-source.sh",
          "scripts/source_inventory.py"),
    _area({"browser", "clients", "release"}, "scripts/browser_package.py"),
    _area({"browser", "clients", "release", "source"}, "scripts/release_versions.py"),
    _area({"clients", "release"}, "scripts/build_lock.py", "scripts/native_distributions.py"),
    _area({"clients", "privacy", "release"}, "scripts/native_package.py"),
    _area(CONTRACTS | BROWSER_SCOPES | {"browser", "clients", "release"}, "scripts/native-build-env.sh"),
    # The SDK gate scans its files with this policy.
    _area({"privacy"}, "scripts/artifact_privacy.py", "scripts/artifact_sensitive.py", outdates={"clients"}),
    _area({"privacy"}, "scripts/test-artifact-privacy.py", "scripts/test-artifact-sensitive.py"),

    # Engine. A change does not select the slow SDK job, although that job compiles the engine.
    _area({"source", "gpu", "wasm"}, "src/graphics/", "src/graphics.rs", "crates/vendor/glyphon/",
          outdates=REUSABLE),
    _area(CONTRACTS | {"source"}, "src/automation/", "src/document/", outdates=REUSABLE),
    _area(CONTRACTS | {"source", "host"}, "src/transport/pty/", "resources/", outdates=REUSABLE),
    _area(CONTRACTS | BROWSER_SCOPES | {"source", "gpu"}, "src/", outdates=REUSABLE),
    _area({"source", "core"}, "tests/"),
    _area({"source", "gpu"}, "examples/gpu_portability/", "scripts/check-gpu-portability.sh",
          ".github/workflows/gpu-portability.yml"),
    _area({"source"}, "examples/", "fuzz/"),

    # Applications and hosts.
    _area({"source", "operations"}, "crates/operations/src/"),
    _area({"source", "operations"}, "crates/operations/", outdates={"clients"}),
    _area({"source", "remote", "bindings", "host"}, "crates/remote/", outdates={"operations", "clients"}),

    # Native SDKs. crates/bindings/typescript is the Node package.
    _area({"source", "clients", "bindings"}, "crates/bindings/src/", "crates/bindings/Cargo.toml"),
    _area({"source", "clients"}, "crates/c/", "crates/bindings/", "LICENSE*",
          "scripts/native*", "scripts/check-native-*", "scripts/report-native-*",
          "scripts/replay-native-*", "scripts/sdk-*"),

    # Browser products. Pages, fonts and package metadata reach no compiled check.
    _area({"source", "browser", "host"}, "crates/wasm/host/"),
    _area({"source", "browser"}, "crates/wasm/example/bashkit/"),
    _area({"source", "browser", "wasm"}, "crates/wasm/src/", "crates/wasm/Cargo.toml", "crates/wasm/Cargo.lock",
          *(f"crates/wasm/checks/{name}.mjs" for name in ("replay", "input", "local", "delta", "packed")),
          "crates/wasm/example/*.js"),
    _area({"source", "browser"}, "crates/wasm/", "scripts/package-browser.py"),
    _area(BROWSER_SCOPES, "scripts/check-browser.sh"),
    _area({"browser"}, ".github/workflows/browser-artifacts.yml"),

    _area(CONTRACTS | {"source"}, "scripts/check-behavior.sh"),
    _area(CONTRACTS, ".github/workflows/behavior.yml"),
    _area({"clients"}, ".github/workflows/native-sdk.yml"),
    # The SDK gate can call a new helper before this table names it.
    _area({"source"}, "scripts/", outdates={"clients"}),
)
# Shared manifests, native VT, other CI definitions and unknown paths: don't guess.
SHARED = _area(ROUTINE)


def owner(path):
    return next((area for area in AREAS if area.owns(path)), SHARED)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("clients")
    name = commands.add_parser("package-name")
    name.add_argument("language", choices=DISTRIBUTIONS)
    name.add_argument("version")
    args = parser.parse_args()
    print("\n".join(CLIENTS) if args.command == "clients" else package_name(args.language, args.version))


if __name__ == "__main__":
    main()
