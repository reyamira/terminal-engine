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



@dataclass(frozen=True)
class Context:
    """The request-specific part of the shared Gihon declarations. Every job of a run uses the same values."""

    policy: str = "routine"  # The policy and the baselines of the seven-SDK gate.
    baseline: str = "none"
    clients: str = "all"  # Installed SDK languages; ABI or shared-native changes require all.
    stress: bool = False  # Lifecycle changes and explicit full/release validation run long native stress.
    glibc: str = "2.28"  # The GNU/Linux baseline of the browser host archive.
    release: bool = False  # Require release-prepared versions in the browser archives.
    # Only local commands select the settings below. Hosted requests keep these values.
    tools_glibc: str = ""  # The GNU/Linux baseline of the command-line tool archives.
    external_source: str = ""  # Another source tree for the external consumer, instead of this checkout.
    external_features: str = "automation,document,render-cpu,render-gpu,vulkan-interop"
    external_acceptance: str = "none"
    external_gpu: str = "none"


# Workflows and CI scripts choose compilers and settings, so every hosted check also depends on them.
_DEFINITION = (".github/", "scripts/ci.py", "scripts/ci_graph.py", "scripts/ci-check.sh", "scripts/products.py",
               "scripts/validation_policy.py", "scripts/repository_policy.py", "scripts/integration_proof.py",
               "scripts/gihon.py", "scripts/install_zig.py", "scripts/build_identity.py", "scripts/cargo_inputs.py")


def definition(files):
    """Return the tracked files that define how CI runs a check."""
    return [path for path in files if path.startswith(_DEFINITION)]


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


# Actions artifact names. A commit or a run attempt follows each prefix.
BASELINE_ARTIFACT = "native-sdk-baseline-linux-x86_64-glibc-"
SDK_ARTIFACT = "native-sdk-package-linux-x86_64-glibc-"
ATTESTATION_ARTIFACT = "native-sdk-attestations-linux-x86_64-glibc-"


@dataclass(frozen=True)
class Check:
    """One CI check. Without a job, it selects a build-free product of ci_preflight.py for the plan job."""

    job: str = ""  # The exact Actions job name. Release evidence requires some of these jobs by name.
    uses_vt: bool = False  # The check links the shared Linux VT product.


_CONTRACT = Check("contracts / Selected engine, remote, binding and operation contracts", uses_vt=True)
_BROWSER_JOB = "Selected WASM and browser host checks"
CONTRACTS = frozenset({"core", "remote", "bindings", "operations"})
BROWSER_SCOPES = frozenset({"wasm", "host"})
CHECKS = {
    **dict.fromkeys(CONTRACTS, _CONTRACT),
    "wasm": Check(_BROWSER_JOB),  # The WASM modules compile VT for their own target.
    "host": Check(_BROWSER_JOB, uses_vt=True),
    "source": Check("portable / Independent source consumer"),
    "gpu": Check("gpu / vulkan / native compile and link", uses_vt=True),
    # The seven installed SDKs, including the Node package, its CLI and its consumers.
    "clients": Check("native / Seven installed SDKs / Linux x86_64 glibc", uses_vt=True),
    # The build-free checks of ci_preflight.py. `browser` checks npm and Cargo metadata.
    "browser": Check(),
    "privacy": Check(),
    "release": Check(),
}
ROUTINE = frozenset(CHECKS)
# The checks with their own job. Gihon can reuse their receipts.
REUSABLE = frozenset(name for name, check in CHECKS.items() if check.job)


@dataclass(frozen=True)
class Area:
    """Tracked paths with one owner.

    A path is exact, a directory with a final "/", or a pattern whose "*" also matches "/".
    `checks` run when the area changes. `outdates` names other checks that compile or run
    the area: a change does not select them, but their old receipts are no longer valid.
    Both together limit the Gihon inputs of a check in scripts/ci_graph.py.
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
    _area(ROUTINE, "scripts/products.py", "scripts/ci.py", "scripts/ci_graph.py", "scripts/test-ci.py",
          "scripts/validation_policy.py", "scripts/test-validation-policy.py", "scripts/test-ci-graph.py",
          "scripts/repository_policy.py", "scripts/test-repository-policy.py",
          "scripts/integration_proof.py", "scripts/test-integration-proof.py",
          "scripts/ci-check.sh", "scripts/ci-vt.py", "scripts/ci-vt-package.sh", "scripts/gihon.py",
          "scripts/build_identity.py", "scripts/install_zig.py"),

    # Declarations and producers that no PR build runs. The planning tests validate every declaration.
    _area({"browser", "privacy", "release"}, "scripts/ci_preflight.py"),
    _area({"release"}, "scripts/native_platforms.py", "scripts/gpu_products.py", "scripts/gpu-producer.py",
          "scripts/tool_products.py"),

    # Tools with exactly known users. The release check is scripts/test-release-tools.py in the
    # plan job. No PR build runs the release driver, its trust checks or the local producers.
    _area({"release"},
          ".github/workflows/sign-local.yml", ".github/workflows/publish-npm.yml",
          "scripts/release.py", "scripts/hosted_release.py", "scripts/local_release.py", "scripts/ci-local.py",
          "scripts/local_handoff.py", "scripts/verify_local_release.py", "scripts/npm_release.py",
          "scripts/local_browser.py", "scripts/local-browser.sh",
          "scripts/browser_gihon.py", "scripts/browser_inputs.py",
          "scripts/local_native_inputs.py", "scripts/local_native_source.py", "scripts/local-native.sh",
          "scripts/local-native-container.sh", "scripts/local-native-prepare.sh", "scripts/local-native.Dockerfile",
          "scripts/local-release-stage.sh",
          "scripts/check-release.sh", "scripts/check-api.py", "scripts/check-api-test.py",
          "scripts/api_surface.py", "scripts/release_checks.py", "scripts/registry_packages.py",
          "scripts/fixtures/registry-consumer/", "scripts/check-path-reproducibility.py",
          "scripts/package-tools.sh", "scripts/package-tools-producer.sh", "scripts/install-native-sdk.sh", "scripts/install-vt.sh",
          "scripts/test-release-tools.py"),
    _area({"release"}, "scripts/release_publication.py", "scripts/crate_publication.py", "scripts/tool_compile.py",
          "scripts/tool_probe.py",
          "scripts/local_handoff_runs.py", "scripts/local_handoff_abandon.py", "scripts/local_release_state.py",
          "scripts/release_coordinator.py", "scripts/next_version.py", "scripts/test-publication.py",
          "scripts/test-release-coordinator.py",
          "scripts/test-local-handoff.py", "scripts/local_recovery_tests.py", "scripts/test-native-graph.py",
          "scripts/test-native-platforms.py",
          "scripts/test-native-recovery.py", "scripts/test-browser-release.py"),
    # The product graph of the seven SDKs. The local browser and release graphs share its helpers.
    _area({"clients", "release"}, "scripts/gihon_packages.py", "scripts/gihon_native_inputs.py",
          "scripts/gihon_history.py", "scripts/cargo_inputs.py", "scripts/node_headers.py",
          "scripts/native_recovery.py"),
    # The hosted source job and the local release run the same package and consumer check.
    _area({"source"}, "scripts/check-source-consumer.sh", "scripts/package-source.sh",
          "scripts/check-external-consumer.sh", "scripts/check-external-consumer-producer.sh",
          "scripts/source_inventory.py"),
    _area({"browser", "clients", "release"}, "scripts/package_files.py"),
    _area({"browser", "release"}, "scripts/browser_package.py", "scripts/browser_stages.py",
          "scripts/browser_compile.py", "scripts/browser_release_checks.py"),
    _area({"browser", "clients", "release", "source"}, "scripts/release_versions.py"),
    _area({"clients", "release"}, "scripts/build_lock.py", "scripts/native_distributions.py"),
    _area({"clients", "privacy", "release"}, "scripts/native_package.py"),
    _area(CONTRACTS | BROWSER_SCOPES | {"browser", "clients", "release"}, "scripts/native-build-env.sh"),
    # The SDK gate scans its files with this policy.
    _area({"privacy"}, "scripts/artifact_privacy.py", "scripts/artifact_sensitive.py", outdates={"clients"}),
    _area({"privacy"}, "scripts/test-artifact-privacy.py", "scripts/test-artifact-sensitive.py"),

    # Engine. A change does not select the slow SDK job, although that job compiles the engine.
    _area({"source", "core", "gpu", "wasm"}, "src/graphics/", "src/graphics.rs", "crates/vendor/glyphon/",
          outdates=REUSABLE),
    _area(CONTRACTS | {"source"}, "src/automation/", "src/document/", outdates=REUSABLE),
    _area(CONTRACTS | {"source", "host"}, "src/transport/pty/", "resources/", outdates=REUSABLE),
    _area(CONTRACTS | BROWSER_SCOPES | {"source", "gpu"}, "src/", outdates=REUSABLE),
    _area({"source", "core"}, "tests/"),
    _area({"source", "gpu"}, "examples/gpu_portability/", "scripts/check-gpu-portability.sh",
          "scripts/gpu-portability-producer.sh",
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

    # Browser pages and fonts need no compilation. The WASM runtime checks read package.json.
    _area({"source", "browser", "host"}, "crates/wasm/host/"),
    _area({"source", "browser"}, "crates/wasm/example/bashkit/"),
    _area({"source", "browser", "wasm"}, "crates/wasm/package.json"),
    _area({"source", "browser", "wasm"}, "crates/wasm/src/", "crates/wasm/Cargo.toml", "crates/wasm/Cargo.lock",
          *(f"crates/wasm/checks/{name}.mjs" for name in ("replay", "input", "local", "delta", "packed")),
          "crates/wasm/example/*.js"),
    _area({"source", "browser"}, "crates/wasm/", "scripts/package-browser.py"),
    _area(BROWSER_SCOPES, "scripts/check-browser.sh"),
    _area({"browser"}, ".github/workflows/browser-artifacts.yml"),

    _area(CONTRACTS | {"source"}, "scripts/check-behavior.sh", "scripts/behavior-producer.sh"),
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
