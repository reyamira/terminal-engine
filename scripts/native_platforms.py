#!/usr/bin/env python3
"""Declare the native C, Python and Node checks of every supported host. Run them on this machine.

    native_HOST_library -> native_HOST_c ------------------------> native_HOST
                        -> native_HOST_wheel -> native_HOST_python -> native_HOST
    node_HOST_sdk -> node_HOST_packages -> node_HOST

Each product needs its real host. No product cross-compiles, and Alpine products run in containers of that host.
scripts/check-native-platform.sh, check-native-musl.sh and check-node-platform.sh are the producers.
Each one runs in a private tree of its declared inputs, so a missing declaration fails instead of passing.

`check native|node --output DIR` builds and checks the packages of this machine, or of its Alpine container with --musl.
A later command reuses the finished products, also after a failure. `products SCOPE` prints the checks of a CI scope.
"""

import argparse
from dataclasses import dataclass
from pathlib import Path
import subprocess
import sys
import tarfile

sys.dont_write_bytecode = True
import build_identity
import cargo_inputs
import gihon_native_inputs
from products import definition

ROOT = Path(__file__).resolve().parents[1]
# Change this label when a pass gets a different meaning. Changed proof files need no new label.
POLICY = "terminal-engine-platform-v1"
NATIVE, NODE, MUSL, CONTAINER = (f"scripts/{name}.sh" for name in (
    "check-native-platform", "check-node-platform", "check-native-musl", "alpine-container"))


@dataclass(frozen=True)
class Host:
    target: str  # The Rust target.
    capability: str  # The runner label that Gihon requires.

    @property
    def musl(self):
        return self.target.endswith("-musl")

    @property
    def library(self):
        return "libterminal_engine_interop." + ("dylib" if self.target.endswith("-darwin") else "so.1")


HOSTS = {
    "linux_x64": Host("x86_64-unknown-linux-gnu", "linux-x64"),
    "linux_arm64": Host("aarch64-unknown-linux-gnu", "linux-arm64"),
    "macos_arm64": Host("aarch64-apple-darwin", "macos-arm64"),
    "macos_x64": Host("x86_64-apple-darwin", "macos-x64"),
    "musl_x64": Host("x86_64-unknown-linux-musl", "linux-x64"),
    "musl_arm64": Host("aarch64-unknown-linux-musl", "linux-arm64"),
}
# The seven-SDK gate covers Linux x86_64 glibc, so no scope selects linux_x64. ARM64 musl runs only the Node check.
NATIVE_HOSTS = tuple(name for name in HOSTS if name != "musl_arm64")
GATE = ("clients", "full-clients", "full")  # The scopes with the seven-SDK gate, the check `clients`.
_NODE_LINUX = ("node_linux_arm64", "node_musl_x64", "node_musl_arm64")
SCOPES = {
    "platforms": ("native_linux_arm64", "native_macos_arm64", "native_musl_x64"),
    "node-macos": ("node_macos_arm64",),
    "node-macos-arm64": ("node_macos_arm64",),
    "node-macos-intel": ("node_macos_x64",),
    "node-linux": _NODE_LINUX,
    "node-linux-arm64": ("node_linux_arm64",),
    "node-musl-x64": ("node_musl_x64",),
    "node-musl-arm64": ("node_musl_arm64",),
    "node-platforms": ("node_macos_arm64", *_NODE_LINUX),
}
INTEL = "native_macos_x64"  # Its host always needs an explicit request.
# Every check that a hosted scope can select, with its Rust target.
CHECKS = {name: HOSTS[name.partition("_")[2]].target
          for name in dict.fromkeys((*(name for scope in SCOPES.values() for name in scope), INTEL))}

# A container gets only these settings of its host.
_CONTAINER_SETTINGS = ("CARGO_PROFILE_RELEASE_OPT_LEVEL", "LIBGHOSTTY_VT_SYS_CPU", "LIBGHOSTTY_VT_SYS_OPTIMIZE")
# The shared probe covers the settings of all compilers. Only these producers read the other ones.
_HOST_SETTINGS = ("NODE_INCLUDE_DIR", "SOURCE_DATE_EPOCH", "TE_NATIVE_BUILD_EPOCH", "TE_SDK_COMPAT_BUILD")
_BASH = {"bash": ("bash", "--version")}
_PYTHON = {"python": ("python3", "-I", "-c",
                      "import sys, zlib; print(sys.version, 'zlib', zlib.ZLIB_RUNTIME_VERSION)")}
_WHEEL = {"python": ("python3", "-I", "-c",
                     "import sys, zlib; from importlib.metadata import version; "
                     "print(sys.version, 'zlib', zlib.ZLIB_RUNTIME_VERSION, *(f'{name}=={version(name)}' for name in "
                     "('build', 'packaging', 'pyproject_hooks', 'setuptools', 'wheel')))")}
_NODE = {"node": ("node", "-p", "JSON.stringify(process.versions)"), "npm": ("npm", "--version")}
_VIM = {"vim": ("vim", "--version")}
_LINUX = {"as": ("as", "--version"), "libc": ("ldd", "--version"), "readelf": ("readelf", "--version")}
# The SDK holds the headers and the stubs of the system libraries. The system itself has no other version command.
_DARWIN = {"sdk": ("xcrun", "--sdk", "macosx", "--show-sdk-version"), "system": ("sw_vers",)}
# These probes also follow overrides such as CC and RUSTC_WRAPPER to the programs that they select.
_COMPILE = {"build": build_identity.probe("settings", "cargo", "rust", "cc", "cxx", "ar", "ld", "zig", "tic")}
# An Alpine build mounts a static Zig program of its host. This probe names that program and installs nothing.
_ALPINE_ZIG = ("scripts/install_zig.py",)
_ALPINE_ZIG_TOOL = {"zig": ("python3", "-B", *_ALPINE_ZIG, "--static", "--identity")}

_PACK = ("scripts/native_compile.py", "scripts/native_package.py", "scripts/package_files.py")
_HEADER = "crates/c/terminal-engine-interop.h"


def checks(scope, intel=False):
    """Return the native platform checks of one scope of native-sdk.yml, without the seven-SDK gate."""
    platforms = scope in ("platforms", "full")
    return {*SCOPES.get("platforms" if platforms else scope, ()), *([INTEL] if intel and platforms else ())}


def _products(files):
    """Return the producers and checks as {name: (host, script, stage, sources, tools, extra fields)}."""
    # The SDK gate compiles the same library and packages in private trees, which proves these input lists.
    sdk = gihon_native_inputs.declarations(ROOT, {}, False, False, False, files)
    compiled = sdk["compiled"].sources
    hosted = tuple(definition(files))
    products = {}

    def tools(host, **groups):
        """Name the tools of one product. Those of an Alpine product come from its image."""
        if host.musl:
            return groups["alpine"]
        system = _DARWIN if host.target.endswith("-darwin") else _LINUX
        return {**_BASH, **system, **groups["native"]}

    for name in NATIVE_HOSTS:
        host, key = HOSTS[name], f"native_{name}"
        script = MUSL if host.musl else NATIVE
        scripts = (NATIVE, *((MUSL, CONTAINER) if host.musl else ()))
        alpine = {"alpine": ("bash", MUSL, "tools"), "docker": ("docker", "--version")}
        zig = _ALPINE_ZIG if host.musl else ()
        compiler = {"build": build_identity.probe("settings", "cc", "ld")}
        verify = {"policy": POLICY, "baseline": "none"}
        products |= {
            f"{key}_library": (host, script, "library",
                               (*scripts, *zig, *compiled, "scripts/report-native-runtime.py"),
                               tools(host, alpine={**alpine, **_ALPINE_ZIG_TOOL}, native={**_COMPILE, **_PYTHON}),
                               {"outputs": (host.library, "runtime.json", "schema.json"), "priority": 100}),
            f"{key}_c": (host, script, "c",
                         (*scripts, _HEADER, "scripts/native-platform-proof.c", *hosted,
                          *(f"crates/c/{file}" for file in ("abi-contract.c", "scenario.c", "scenario.h", "sdk-proof.c"))),
                         tools(host, alpine=alpine, native=compiler),
                         {"dependencies": (f"{key}_library",), "verify": verify, "priority": 10}),
            # The notices of a wheel come from the locked Rust sources of the library.
            f"{key}_wheel": (host, script, "wheel", (*scripts, *compiled, *sdk["payload_python"].sources),
                             tools(host, alpine=alpine, native={**_WHEEL, "build": build_identity.probe("cargo", "rust")}),
                             {"dependencies": (f"{key}_library",)}),
            f"{key}_python": (host, script, "python",
                              (*scripts, *hosted, *(file for file in sdk["check_python"].sources
                                                    if file.startswith("crates/bindings/"))),
                              tools(host, alpine=alpine, native={**_WHEEL, **_VIM}),
                              {"dependencies": (f"{key}_wheel",), "verify": verify}),
            key: (host, script, "agree", (*scripts, *hosted), tools(host, alpine=alpine, native=_PYTHON),
                  {"dependencies": tuple(f"{key}_{part}" for part in ("library", "c", "wheel", "python")),
                   "verify": verify}),
        }
    node = tuple(dict.fromkeys((*sdk["typescript_compiled"].sources, *sdk["payload_typescript"].sources)))
    for name, host in HOSTS.items():
        key = f"node_{name}"
        scripts = (NODE, *((CONTAINER,) if host.musl else ()))
        docker = {"docker": ("docker", "--version")}
        build = {**docker, "alpine": ("bash", NODE, "build-tools", host.target)}
        zig = _ALPINE_ZIG if host.musl else ()
        products |= {
            f"{key}_sdk": (host, NODE, "sdk",
                           (*scripts, *zig, *compiled, *_PACK, _HEADER, "crates/c/build-target.sh",
                            "crates/c/abi-policy.json", "scripts/release_versions.py"),
                           tools(host, alpine={**build, **_ALPINE_ZIG_TOOL},
                                 native={**_COMPILE, **_PYTHON}),
                           {"priority": 100}),
            f"{key}_packages": (host, NODE, "packages", (*scripts, *_PACK, *node),
                                tools(host, alpine=build, native={
                                    "build": build_identity.probe("settings", "cxx", "ld"), **_PYTHON, **_NODE}),
                                {"dependencies": (f"{key}_sdk",), "outputs": ("archives.tar", "stage.tar")}),
            key: (host, NODE, "consumer",
                  (*scripts, *hosted, "crates/bindings/typescript/check-package.mjs", "crates/bindings/typescript/tests",
                   "crates/bindings/conformance/local-pty.tsv"),
                  tools(host, alpine={**docker, "alpine": ("bash", NODE, "consumer-tools", host.target)},
                        native={**_NODE, **_VIM}),
                  {"dependencies": (f"{key}_packages",), "verify": {"policy": POLICY, "baseline": "none"}}),
        }
    return products


def _expand(files, sources):
    """Return the tracked files that SOURCES name. An exact path can also be a new file."""
    below = {}
    for file in files:
        for parent in Path(file).parents:
            below.setdefault(parent.as_posix(), []).append(file)

    def expand(source):
        if source in below:
            return below[source]
        if not (ROOT / source).is_file():
            raise ValueError(f"Missing input of a native platform check: {source}")
        return [source]

    return [sorted({file for source in group for file in expand(source)}) for group in sources]


def declarations(files, _context=None):
    """Return the Gihon fields of every product. FILES are the tracked files of this checkout."""
    products = _products(files)
    declared = {}
    # Gihon runs a probe script in the private tree too, so the script is an input.
    inputs = _expand(files, [
        (*sources, *(build_identity.SOURCES if "build" in tools else ()))
        for _host, _script, _stage, sources, tools, _extra in products.values()])
    for generated, (name, (host, script, stage, _sources, tools, extra)) in zip(inputs, products.items()):
        declared[name] = {
            "generated": generated, "isolated": True, "empty_files": cargo_inputs.empty_files(ROOT, generated),
            "tools": tools, "environment": _CONTAINER_SETTINGS if host.musl else _HOST_SETTINGS,
            "requires": [host.capability],
            "target": host.target, "command": ["bash", script, stage, host.target], **extra}
    return declared


def deliveries(check):
    """Return the products of one check that its users and its CI job keep."""
    return (f"{check}_library", f"{check}_wheel") if check.startswith("native_") else (f"{check}_packages",)


def arrange(check, recovered, output):
    """Give the recovered products of one check their public file names below the new directory OUTPUT."""
    output.mkdir(parents=True)
    if check.startswith("native_"):
        for file in (recovered / f"{check}_library").iterdir():
            file.rename(output / file.name)
        archive, destination = recovered / f"{check}_wheel", output / "wheels"
    else:
        archive, destination = recovered / f"{check}_packages/archives.tar", output
    with tarfile.open(archive) as tar:
        tar.extractall(destination, filter="data")


def check(kind, musl, output):
    """Run one check of this machine through the shared graph, then keep its exact tested packages."""
    import tempfile
    import ci_graph
    machine = ci_graph.host()
    name, = (f"{kind}_{name}" for name, host in HOSTS.items() if (host.capability, host.musl) == (machine, musl))
    if kind == "native" and name.removeprefix("native_") not in NATIVE_HOSTS:
        raise ValueError("The native C and Python check of Alpine supports x86_64 only")
    build = ci_graph.run_local([name])
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=f".{output.name}.", dir=output.parent) as temporary:
        recovered, arranged = Path(temporary, "recovered"), Path(temporary, "output")
        ci_graph.recover(build["digest"], deliveries(name), recovered)
        arrange(name, recovered, arranged)
        arranged.rename(output)
    print(f"{name} passed. Tested packages: {output}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    command = commands.add_parser("check", help="build and check the packages of this machine")
    command.add_argument("kind", choices=("native", "node"))
    command.add_argument("--musl", action="store_true", help="use an Alpine container of this Linux machine")
    command.add_argument("--output", type=Path, required=True, help="new directory for the tested packages")
    command = commands.add_parser("products", help="print the checks of a scope of native-sdk.yml")
    command.add_argument("scope", choices=(*GATE, *SCOPES))
    command.add_argument("--intel", action="store_true")
    command = commands.add_parser("deliveries", help="print the products that a check keeps")
    command.add_argument("check")
    command = commands.add_parser("arrange", help="give recovered products their public file names")
    command.add_argument("check")
    command.add_argument("recovered", type=Path)
    command.add_argument("output", type=Path)
    args = parser.parse_args()
    try:
        if args.command == "check":
            if args.output.exists():
                raise ValueError(f"The output already exists: {args.output}")
            check(args.kind, args.musl, args.output.absolute())
        elif args.command == "products":
            gate = {"clients"} if args.scope in GATE else set()
            print(",".join(sorted(gate | checks(args.scope, args.intel))))
        elif args.command == "deliveries":
            print(",".join(deliveries(args.check)))
        else:
            arrange(args.check, args.recovered, args.output)
    except (OSError, ValueError, tarfile.TarError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Native platform {args.command} failed: {error}\n")


if __name__ == "__main__":
    main()
