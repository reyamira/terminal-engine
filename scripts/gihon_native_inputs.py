"""Declare every product of the native SDK graph for scripts/gihon_packages.py. This module only holds data.

    compiled -> payload_c -> payload_* -> client_* -> check_*
                payload_* -> release packages -> verify_* -> routine
    compiled -> compatibility + fixtures -> checks -> baseline

`compiled` holds only the canonical library, complete schema and build record.
All clients and behavior checks use commit-free payloads, so an unrelated commit repeats none of them.
A release package such as `go` adds the commit. `verify_go` proves that and uses its exact installed bytes.
scripts/native_stages.py runs each producer in a private tree with only the sources named here.
"""

from dataclasses import dataclass, replace
from pathlib import Path
import subprocess

import build_identity
import cargo_inputs
from products import CLIENTS, TARGET

MANIFEST = "crates/c/Cargo.toml"
LIBRARY = "libterminal_engine_interop.so.1"
COMPILED = (LIBRARY, "schema.json", "record.tar")
COMPATIBILITY = ("next.so.1", "next-schema.json")
FIXTURES = ("remote_python", "terminal-engine-device", "decoder-properties")
REPORTS = ("runtime.json", "decoder-report.json", "decoder-sanitized-report.json")
BASELINE = ("baseline.tar.gz", "baseline.tar.gz.sha256")
# Change this label when a pass gets a different meaning. Changed proof files need no new label.
POLICY = "terminal-engine-native-v2"


@dataclass(frozen=True)
class Product:
    stage: tuple[str, ...]  # Arguments of PROGRAM.
    sources: tuple[str, ...]  # Files, or directories with only tracked files.
    # Gihon identifies each tool by its program bytes and by the output of this stable version command.
    tools: dict[str, tuple[str, ...]]
    dependencies: tuple[str, ...] = ()
    outputs: tuple[str, ...] = ()  # Without names, the product is one file.
    environment: tuple[str, ...] = ()  # Caller settings that can change the product.
    external: tuple[str, ...] = ()  # Names of content outside the checkout. See gihon_packages.external_settings.
    commit_bound: bool = False
    verify: str = ""  # The baseline label of a check. A check produces only its receipt.
    priority: int = 0  # Start long dependency chains first.
    program: str = "scripts/native_stages.py"


_BASH = {"bash": ("bash", "--version")}
# Archive bytes also depend on Python's zlib.
_PYTHON = {"python": ("python3", "-I", "-c",
                      "import sys, zlib; print(sys.version, 'zlib', zlib.ZLIB_RUNTIME_VERSION)")}
_WHEEL = {"python": ("python3", "-I", "-c",
                     "import sys, zlib; from importlib.metadata import version; "
                     "print(sys.version, 'zlib', zlib.ZLIB_RUNTIME_VERSION, *(f'{name}=={version(name)}' for name in "
                     "('build', 'packaging', 'pyproject_hooks', 'setuptools', 'wheel')))")}
_ELF = {"readelf": ("readelf", "--version")}
# Linked output also depends on the assembler, the linker and the system C library.
_LINK = {"as": ("as", "--version"), "ld": ("ld", "--version"), "libc": ("ldd", "--version")}
# CC and CXX can select other programs, which the version of the default compiler does not show.
_CC = {"cc": build_identity.probe("cc"), **_LINK}
_CXX = {"cxx": build_identity.probe("cxx")}
_NODE = {"node": ("node", "-p", "JSON.stringify(process.versions)"), "npm": ("npm", "--version")}
_JAVA = {"java": ("java", "-version")}
_KOTLIN = {"kotlinc": ("kotlinc", "-version"), **_JAVA}
_SWIFT = {"swift": ("swift", "--version")}
_BASE = {**_BASH, **_PYTHON}

_COMPILER = ("scripts/native_compile.py", "scripts/native_package.py", "scripts/package_files.py")
_STAGES = ("scripts/native_stages.py", *_COMPILER, "scripts/release_versions.py", MANIFEST, "crates/c/abi-policy.json")
_DISTRIBUTIONS = ("scripts/native_archive.py", "scripts/native_distributions.py", "scripts/products.py")
_BASELINE = (*_STAGES, *_DISTRIBUTIONS, "scripts/native-sdk-baseline.py",
             "scripts/artifact_privacy.py", "scripts/artifact_sensitive.py")
_HEADER = "crates/c/terminal-engine-interop.h"
_SCHEMA = ("crates/c/schema.json", "crates/c/schema.py")
_CONFORMANCE = "crates/bindings/conformance/local-pty.tsv"
_COMPILER_PATHS = ("scripts/native-build-env.sh", "crates/native/libghostty-vt-sys/native/compiler-paths.sh")


def _in(directory, *names):
    return tuple(f"{directory}/{name}" for name in names)


def _compiled(root, imported_vt, files):
    """Declare the canonical library producer, without compatibility or fixture work.

    Imported VT is attested and identified by TE_CI_VT_MANIFEST_SHA256, so it does not need Zig.
    """
    manifests = cargo_inputs.manifests(root, MANIFEST)
    # The notices include the license files beside each local manifest.
    licenses = [name for name in files if Path(name).name.startswith(("LICENSE", "NOTICE", "UPSTREAM"))
                and (Path(name).parent / "Cargo.toml").as_posix() in manifests]
    return Product(
        ("compiled",),
        (*_COMPILER, *manifests, *cargo_inputs.settings_files(root, manifests), *licenses,
         "crates/c/Cargo.lock", "LICENSE-APACHE", "LICENSE-MIT", *_COMPILER_PATHS, *_SCHEMA,
         *_in("crates/c", "build-library.sh", "build.rs", "dispatch.py", "exports.map", "ffi.rs",
              "schema-compat.rs", "wait.rs", "sdk"),
         *_in("crates/bindings", "src", "licenses", "python/generate.py", "python/native.py"),
         "crates/remote/src",
         *_in("crates/native/libghostty-vt-sys", "build.rs", "src", "native", "licenses"),
         *_in("crates/native/libghostty-vt", "build.rs", "src"),
         "build.rs", "README.md", "resources/ghostty", "resources/terminal-engine", "src/lib.rs", "src/error.rs",
         *(path for name in ("automation", "document", "intelligence", "interaction", "model", "observability",
                             "observation", "persistence", "runtime", "terminal", "transport")
           for path in (f"src/{name}.rs", f"src/{name}"))),
        {**_BASE, **_CC, **_CXX, **_ELF, "ar": ("ar", "--version"), "cargo": ("cargo", "--version"),
         "rustc": ("rustc", "-vV"), "strip": ("strip", "--version"), "tar": ("tar", "--version"), "tic": ("tic", "-V"),
         **({} if imported_vt else {"zig": ("zig", "version")})},
        outputs=COMPILED,
        environment=("CARGO_PROFILE_RELEASE_OPT_LEVEL", "CC", "CXX", "LIBGHOSTTY_VT_SYS_CPU",
                     "LIBGHOSTTY_VT_SYS_OPTIMIZE", "TE_CI_LLD", "TE_CI_VT_MANIFEST_SHA256", "TE_NATIVE_BUILD_EPOCH"),
        external=("cargo_configuration", *(() if imported_vt else ("zig_packages",))), priority=100,
        program=_COMPILER[0])


def _rust_products(root, imported_vt, files):
    library = _compiled(root, imported_vt, files)
    compatibility = replace(
        library, stage=("compatibility",),
        sources=(*library.sources, "crates/c/contract/next-sdk.py", "crates/c/contract/next-sdk.rs"),
        dependencies=("compiled",), outputs=COMPATIBILITY, priority=0)
    fixtures = replace(
        library, stage=("fixtures",),
        sources=(*library.sources, "crates/bindings/examples/remote_python.rs"),
        dependencies=("compiled",), outputs=FIXTURES, priority=0)
    return {"compiled": library, "compatibility": compatibility, "fixtures": fixtures}


_KOTLIN_PACKAGE = (*_in("crates/bindings", "generate-bindings.sh", "package-native.sh", "kotlin/CONSUMING.txt",
                        "kotlin/generate.py", "kotlin/runtime.kt"), *_SCHEMA)
_NODE_PACKAGE = _in("crates/bindings/typescript", "build-native.mjs", "cli.cjs", "generate.mjs", "native-linkage.mjs",
                    "native-target.mjs", "native/bridge.cc", "native/exports.map", "package.json", "package.mjs",
                    "package.sh", "src/index.ts", "src/lifecycle.ts", "src/platform.ts", "src/runtime.ts",
                    "targets.json", "tsconfig.json")

# These packages name no commit. Their archive times are fixed too.
_PAYLOADS = {
    "c": Product(
        ("package", "c"),
        (*_STAGES, _HEADER, *_SCHEMA,
         *_in("crates/c", "abi-contract.c", "c-proof.c", "package.sh", "python-proof.py", "scenario.c",
              "scenario.h", "sdk-proof.c")),
        {**_BASE, **_CC, **_ELF, "gzip": ("gzip", "--version"), "tar": ("tar", "--version")},
        ("compiled",), environment=("CC",), priority=100),
    "csharp": Product(
        ("package", "csharp"),
        (*_STAGES, *_SCHEMA, *_in("crates/bindings/csharp", "generate.py", "package.sh", *_in(
            "package", "Errors.cs", "IEventListener.cs", "Native.cs", "SdkObject.cs", "TerminalEngine.csproj",
            "WireReader.cs", "WireWriter.cs"))),
        {**_BASE, "dotnet": ("dotnet", "--version")}, ("payload_c",), priority=20),
    "go": Product(
        ("package", "go"),
        (*_STAGES, "crates/bindings/LICENSE-APACHE", "crates/bindings/LICENSE-MIT",
         *_in("crates/bindings/go", "bridge.c", "bridge.h", "generate.py", "native.go", "native_test.go",
              "package.py", "wire.go")),
        # Without files, gofmt formats its empty input. It has no version command.
        {**_BASE, "gofmt": ("gofmt",)}, ("payload_c",), priority=10),
    "kotlin": Product(
        ("package", "kotlin"), (*_STAGES, *_KOTLIN_PACKAGE), _BASE,
        ("payload_c", "kotlin_classes"), priority=30),
    "python": Product(
        ("package", "python"),
        (*_STAGES, *_SCHEMA, *_in("crates/bindings", "generate-bindings.sh", "package-python.sh"),
         *_in("crates/bindings/python", "generate.py", "native.py", "prepare-package.py", "reference.py",
              "runtime.py")),
        {**_BASH, **_WHEEL}, ("payload_c",), priority=20),
    "swift": Product(
        ("package", "swift"),
        (*_STAGES, _HEADER, *_SCHEMA, *_in("crates/bindings", "generate-bindings.sh", "package-native.sh",
                                          "swift/generate.py", "swift/runtime.swift")),
        {**_BASE, **_ELF, **_SWIFT}, ("payload_c",), priority=30),
    "typescript": Product(
        ("package", "typescript"), (*_STAGES, *_NODE_PACKAGE), {**_BASE, **_ELF, **_NODE},
        ("payload_c", "typescript_compiled"), priority=20),
}
# Compiler output that the payloads contain.
_COMPILERS = {
    "kotlin_classes": Product(
        ("kotlin-classes",), (*_STAGES, *_KOTLIN_PACKAGE), {**_BASE, **_KOTLIN}, ("compiled",),
        environment=("TE_CI_KOTLIN_SINGLE",), external=("jna",), priority=40),
    "node_dependencies": Product(
        ("node-dependencies",), (*_STAGES, "crates/bindings/typescript/package.json"), {**_PYTHON, **_NODE},
        priority=50),
    "typescript_compiled": Product(
        ("typescript-compiled",), (*_STAGES, _HEADER, *_NODE_PACKAGE, *_COMPILER_PATHS, "scripts/node_headers.py"),
        {**_BASE, **_NODE, **_LINK, **_CXX}, ("compiled", "node_dependencies"),
        outputs=("dist.tar", "bridge.node"), environment=("CXX",), external=("node_headers",), priority=30),
}


def _client(language, sources, tools, dependencies=(), environment=(), external=(), priority=0):
    package = () if language == "c" else (f"payload_{language}",)
    return Product(("client", language), (*_BASELINE, *sources), {**_BASE, **_ELF, **tools},
                   ("payload_c", *package, *dependencies), environment=environment, external=external, priority=priority)


_BINDINGS = "crates/bindings"
_CLIENTS = {
    "c": _client("c", (_HEADER, *_in("crates/c", "c-proof.c", "client.sh", "contract", "replay.sh", "scenario.c",
                                     "scenario.h", "sdk-proof.c")), _CC, environment=("CC",)),
    "csharp": _client("csharp", (_CONFORMANCE, *_in(f"{_BINDINGS}/csharp", "client.sh", "proof", "replay.sh")),
                      {"dotnet": ("dotnet", "--version")}, priority=20),
    "go": _client("go", _in(f"{_BINDINGS}/go", "client.sh", "proof.go", "replay.sh"),
                  {"go": ("go", "version"), **_CC}, environment=("GO_LICENSE_FILE",), priority=10),
    "kotlin": _client("kotlin", (_CONFORMANCE, *_in(f"{_BINDINGS}/kotlin", "client.sh", "device-proof.kt", "parity.py",
                                                    "proof.kt", "remote-proof.kt", "replay.sh")),
                      _KOTLIN, environment=("TE_CI_KOTLIN_SINGLE",), external=("jna",), priority=30),
    "python": _client("python", (_CONFORMANCE, *_in(f"{_BINDINGS}/python", "client.sh", "conformance.py",
                                                    "contracts.py", "device-proof.py", "generate.py", "native.py",
                                                    "parity.py", "proof.py", "remote-proof.py", "replay.sh")), {}),
    "swift": _client("swift", (_CONFORMANCE, *_in(f"{_BINDINGS}/swift", "client.sh", "device-proof.swift", "parity.py",
                                                  "proof.swift", "remote-proof.swift", "replay.sh")),
                     {**_SWIFT, **_CC, "ld_bfd": ("ld.bfd", "--version"), "objcopy": ("objcopy", "--version")},
                     environment=("TE_CI_SWIFT_ONONE",), priority=30),
    "typescript": _client("typescript", (_CONFORMANCE, *_in(
        f"{_BINDINGS}/typescript", "check-package.mjs", "client.sh", "native-linkage.mjs", "native-target.mjs",
        "package.json", "package.mjs", "proof.ts", "replay.sh", "targets.json", "tests")),
        {**_NODE, "vim": ("vim", "--version")}, ("node_dependencies",), priority=20),
}
_RUNTIMES = {"c": {}, "csharp": {"dotnet": ("dotnet", "--version")}, "go": {}, "kotlin": _JAVA,
             "python": {**_WHEEL, "vim": ("vim", "--version")}, "swift": _SWIFT, "typescript": _NODE}
_REPLAY = (*_STAGES, *_SCHEMA, *_in("scripts", "native-device-fixture.py", "replay-native-client.sh"),
           "crates/bindings/swift/replay.sh")


def _runs(stage, language, sources, dependencies, label, priority=0):
    """Return a check that runs one compiled client."""
    return Product((*stage, language), (*_REPLAY, *sources),
                   {**_BASE, **_ELF, "libc": ("ldd", "--version"), **_RUNTIMES[language]},
                   tuple(dict.fromkeys(("payload_c", "fixtures", *dependencies))),
                   external=("jna",) if language == "kotlin" else (),
                   environment=("TE_SDK_SWIFT_RUNTIME_PATH",) if language == "swift" else (),
                   verify=label, priority=priority)


def _release(language):
    """Return the package that names the commit, and the check that compares it with its payload and uses it."""
    package = Product(("assemble", language), (*_STAGES, *_DISTRIBUTIONS, "scripts/native_provenance.py"), _PYTHON,
                      (f"payload_{language}",), commit_bound=True, priority=80)
    sources = {
        # The C validator compares the archive with the licenses of this checkout.
        "c": ("LICENSE-APACHE", "LICENSE-MIT", "resources/ghostty/licenses"),
        "csharp": (f"{_BINDINGS}/csharp/proof/Proof.csproj",),
        "python": (f"{_BINDINGS}/python/verify-wheel.py",)}
    check = _runs(("verify",), language, (*_DISTRIBUTIONS, *sources.get(language, ())),
                  (language, f"payload_{language}", f"client_{language}"), "release-package", 70)
    return package, replace(check, commit_bound=True)


def declarations(root, baselines, required, bootstrap, imported_vt, files=None, languages=CLIENTS, stress=False):
    """Return every product by name.

    BASELINES maps each supplied role to the SHA-256 of its archive and to the languages that it preserves.
    Roles with the same archive share their replays, because these would run the same bytes twice.
    FILES are the source files of ROOT. An extracted source archive has no Git data and must supply them.
    """
    languages = tuple(language for language in CLIENTS if language in languages)
    if not languages:
        raise ValueError("Select at least one SDK language")
    if files is None:
        files = subprocess.check_output(["git", "ls-files", "-z"], cwd=root, text=True).split("\0")[:-1]
    products = {**_rust_products(root, imported_vt, files), **_COMPILERS,
                **{f"payload_{language}": payload for language, payload in _PAYLOADS.items()},
                **{f"client_{language}": client for language, client in _CLIENTS.items()}}
    checks = {}
    for language in CLIENTS:
        products[language], checks[f"verify_{language}"] = _release(language)
        extra = ("payload_python",) if language == "python" else ()
        sources = (_CONFORMANCE, *_DISTRIBUTIONS, *_in(f"{_BINDINGS}/python", "applications.py", "bulk-buffer-proof.py",
                                      "conformance.py", "contracts.py", "device-proof.py", "parity.py", "proof.py",
                                      "remote-proof.py", "verify-wheel.py")) if language == "python" else ()
        checks[f"check_{language}"] = _runs(("check",), language, sources,
                                            ("compatibility", f"client_{language}", *extra), "replacement-sdk", 10)
    abi = Product(("abi",), (*_BASELINE, *_SCHEMA, *_in("crates/c", "exports.map", "run-proof.sh")),
                  {**_BASE, **_CC, **_ELF, "nm": ("nm", "--version"), "pkg_config": ("pkg-config", "--version")},
                  ("payload_c",), environment=("CC",), verify="current-sdk")
    checks["abi"] = abi
    checks["privacy"] = Product(("privacy",), _BASELINE, {**_PYTHON, **_ELF}, ("payload_c",), verify="artifact-privacy")
    lifecycle = Product(("stress",), (*_STAGES, *_in("crates/c", "stress.c", "stress.sh")), {**_BASE, **_CC},
                        ("payload_c",), environment=("CC",), verify="lifecycles", priority=-10)
    checks["stress"] = lifecycle
    checks["stress_sanitized"] = replace(lifecycle, stage=("stress", "--sanitize"))
    checks["decoder"] = Product(("decoder",), _STAGES, _PYTHON, ("fixtures",), verify="decoder-properties")
    replayed = set()
    for role, (digest, baseline_languages) in baselines.items():
        if digest in replayed:
            continue
        replayed.add(digest)
        checks[f"abi_{role}"] = replace(abi, stage=("abi", role), verify=digest)
        for language in baseline_languages:
            checks[f"replay_{role}_{language}"] = _runs(("replay", role), language, _BASELINE, (), digest)
    products |= checks
    products["reports"] = Product(
        ("reports",), (*_STAGES, _HEADER, "crates/c/decoder", "scripts/report-native-runtime.py"),
        {**_BASE, **_CC, **_ELF}, ("payload_c",), outputs=REPORTS, environment=("CC",))
    routine = ("abi", "privacy", "decoder", "reports",
               *(item for language in dict.fromkeys(("c", *languages))
                 for item in (language, f"check_{language}", f"verify_{language}")),
               *(("stress", "stress_sanitized") if stress else ()))
    products["routine"] = Product(("routine", *dict.fromkeys(("c", *languages))), (*_STAGES, *_DISTRIBUTIONS),
                                  _PYTHON, tuple(dict.fromkeys(routine)), verify="routine-sdk")
    policy = [flag for flag, chosen in (("--required", required), ("--bootstrap", bootstrap)) if chosen]
    products["upgrades"] = Product(
        ("upgrades", *(f"--{role}={digest}" for role, (digest, _) in baselines.items()), *policy),
        _BASELINE, {**_PYTHON, **_ELF, "libc": ("ldd", "--version")}, ("c",), priority=90)
    # The saved baseline exists only if every check passed.
    products["baseline"] = Product(
        ("baseline",), _BASELINE, {**_PYTHON, **_ELF, **_NODE, "libc": ("ldd", "--version")},
        (*CLIENTS, *(f"client_{language}" for language in CLIENTS), "upgrades", "reports", *checks),
        outputs=BASELINE)
    return products


def fields(root, product, settings, dirty):
    """Return the Gihon fields of one product. SETTINGS maps external input names to their digests."""
    # Gihon runs a probe script in the private tree too, so the script is an input.
    probed = any(set(build_identity.SOURCES) & set(command) for command in product.tools.values())
    sources = (*product.sources, *(build_identity.SOURCES if probed else ()))
    files = sorted(cargo_inputs.tracked(root, dict.fromkeys(sources)))
    declared = {
        # `generated` means exact files. Reviewed changes to them need no commit first.
        "generated": files, "isolated": True, "tools": product.tools, "target": TARGET,
        "environment": product.environment, "dependencies": product.dependencies, "outputs": product.outputs,
        "settings": {name: settings[name] for name in product.external}, "priority": product.priority,
        "command": ["python3", "-B", product.program, *product.stage]}
    if product.program == _COMPILER[0]:
        declared["empty_files"] = cargo_inputs.empty_files(root, files)
    if product.commit_bound:
        declared["commit_bound"] = True
        declared["settings"]["source_dirty"] = "true" if dirty else "false"
    if product.verify:
        declared["verify"] = {"policy": POLICY, "baseline": product.verify}
    return declared
