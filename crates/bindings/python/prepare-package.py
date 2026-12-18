"""Prepare host-native packages, including their target and redistribution notices."""

import ast
import argparse
import ctypes
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import struct
import subprocess
import sys
import sysconfig

from packaging.version import Version


def native_target(library):
    """Reject cross-target or unloadable libraries before assigning host package tags."""
    machine = platform.machine().lower()
    arch = {"amd64": "x86_64", "arm64": "aarch64"}.get(machine, machine)
    if arch not in ("x86_64", "aarch64") or struct.calcsize("P") != 8:
        raise ValueError("Only 64-bit x86_64 and aarch64 hosts are supported")
    with library.open("rb") as stream:
        header = stream.read(32)
    if sys.platform == "linux":
        if header[:6] != b"\x7fELF\x02\x01" or len(header) < 20:
            raise ValueError("Expected a little-endian ELF64 shared library")
        kind, cpu = struct.unpack_from("<HH", header, 16)
        if kind != 3 or cpu != {"x86_64": 62, "aarch64": 183}[arch]:
            raise ValueError("Native library does not match this host architecture")
    elif sys.platform == "darwin":
        # Fat binaries need slice-specific deployment metadata. Do not label them
        # as a host-only wheel or package without inspecting every slice.
        if header[:4] != b"\xcf\xfa\xed\xfe" or len(header) < 16:
            raise ValueError("Expected a thin little-endian Mach-O 64-bit library")
        cpu, _, kind = struct.unpack_from("<III", header, 4)
        if cpu != {"x86_64": 0x01000007, "aarch64": 0x0100000C}[arch] or kind != 6:
            raise ValueError("Native library does not match this host architecture")
    else:
        raise ValueError("Only Linux and macOS are supported")
    ctypes.CDLL(str(library.resolve()))
    if os.environ.get("_PYTHON_HOST_PLATFORM"):
        raise ValueError("_PYTHON_HOST_PLATFORM cannot relabel a host-native package")
    package_platform = sysconfig.get_platform()
    if sys.platform == "darwin":
        # Python can advertise an older deployment target or universal2.
        # This library only promises compatibility with this host.
        major, minor, *_ = platform.mac_ver()[0].split(".")
        if int(major) >= 11:
            minor = "0"  # PEP 425 macOS tags use major.0 since macOS 11.
        package_platform = f"macosx-{major}.{minor}-{'arm64' if arch == 'aarch64' else arch}"
    return {"os": sys.platform, "architecture": arch, "platform": package_platform,
            "library_sha256": hashlib.sha256(library.read_bytes()).hexdigest()}


def copy_notices(bindings_root, destination):
    for name in ("LICENSE-MIT", "LICENSE-APACHE"):
        shutil.copyfile(bindings_root / name, destination / name)
    notices = destination / "notices"
    if notices.exists():
        shutil.rmtree(notices)
    shutil.copytree(bindings_root.parent / "native/libghostty-vt-sys/licenses", notices / "native")
    resources = bindings_root.parents[1] / "resources/ghostty"
    shutil.copytree(resources / "licenses", notices / "resources")
    for name in ("NOTICE.txt", "NOTICE-dependencies.txt"):
        shutil.copyfile(resources / name, notices / name)
    shutil.copyfile(bindings_root.parents[1] / "scripts/license-inventory.json",
                    notices / "license-inventory.json")
    (notices / "REDISTRIBUTION.txt").write_text(
        "These notices preserve project, native and embedded-resource attribution.\n"
        "license-inventory.json covers all locked Cargo dependencies, not just this binary.\n"
        "It records license expressions and source checksums, not complete license texts.\n"
        "This package is not a complete third-party binary redistribution license bundle.\n"
        "Before redistribution, collect the applicable Rust dependency license texts and\n"
        "copyright notices, and review the actual linked system/compiler runtimes.\n"
        "For MPL-2.0 code, provide recipients with the corresponding Source Code Form\n"
        "and an explicit source availability notice, including local modifications.\n"
        "See native/NOTICE and NOTICE-dependencies.txt for pinned sources and obligations.\n"
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("generated", type=Path)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--native", choices=("swift", "kotlin"),
                        help="Prepare shared notices and target metadata for a native SDK")
    args = parser.parse_args()
    library_name = {
        "linux": "libterminal_engine_bindings.so",
        "darwin": "libterminal_engine_bindings.dylib",
    }.get(sys.platform)
    if library_name is None:
        parser.error("Only Linux and macOS are supported")
    module = args.generated / "terminal_engine_bindings.py"
    library = args.generated / library_name
    if not library.is_file() or (not args.native and not module.is_file()):
        parser.error("Generate bindings with their shared library first")
    try:
        target = native_target(library)
    except (OSError, ValueError) as error:
        parser.error(str(error))
    bindings_root = Path(__file__).resolve().parents[1]
    args.destination.mkdir(parents=True, exist_ok=True)
    copy_notices(bindings_root, args.destination)
    if args.native:
        (args.destination / "native-target.json").write_text(json.dumps(target, indent=2) + "\n")
        print(args.destination.resolve())
        return
    shutil.copytree(
        args.generated / "uniffi-source", args.destination / "notices/uniffi"
    )
    declarations = {
        node.name
        for node in ast.parse(module.read_text()).body
        if isinstance(node, (ast.ClassDef, ast.FunctionDef))
    }
    features = ["local"]
    for feature, symbol in (
        ("remote", "RemoteClient"),
        ("device", "DeviceClient"),
        ("directory", "DeviceDirectoryEntry"),
    ):
        if symbol in declarations:
            features.append(feature)
    package = args.destination / "terminal_engine_bindings"
    if package.exists():
        shutil.rmtree(package)
    for stale in (args.destination / "build", args.destination / "terminal_engine_bindings.egg-info"):
        if stale.exists():
            shutil.rmtree(stale)
    package.mkdir(parents=True, exist_ok=True)
    source = module.read_text()
    statements = ast.parse(source).body
    prologue = max(
        (node.end_lineno for node in statements
         if isinstance(node, ast.ImportFrom) and node.module == "__future__"),
        default=0,
    )
    lines = source.splitlines(keepends=True)
    # Validate the generated API against the library before assigning a version.
    native = json.loads(subprocess.check_output(
        [sys.executable, "-I", "-c",
         "import json, sys; sys.path.insert(0, sys.argv[1]); "
         "import terminal_engine_bindings as te; print(te.native_build_info())",
         str(args.generated.resolve())],
        text=True,
    ))
    if native["features"] != features:
        parser.error("Native library features do not match the generated API")
    (package / "__init__.py").write_text(
        "".join(lines[:prologue])
        + "\nfrom ._runtime import validate_library as _validate_library\n"
        "_validate_library()\n" + "".join(lines[prologue:])
        + "\nfrom ._runtime import validate_api as _validate_api\n"
        "_validate_api(native_build_info())\n"
        "del _validate_library, _validate_api\n"
    )
    shutil.copyfile(Path(__file__).with_name("runtime.py"), package / "_runtime.py")
    # Dereference the generator's symlink. Wheels must work without the checkout.
    shutil.copyfile(library, package / library_name)
    workspace = json.loads(
        subprocess.check_output(
            [
                "cargo",
                "metadata",
                "--no-deps",
                "--locked",
                "--offline",
                "--format-version=1",
            ],
            cwd=bindings_root,
        )
    )
    version = next(
        p["version"]
        for p in workspace["packages"]
        if p["name"] == "terminal-engine-bindings"
    )
    if native["engine_version"] != version:
        parser.error(
            f"Native library version {native['engine_version']} does not match source version {version}"
        )
    # Derive the variant from the generated API, including when --library is used.
    # Local versions distinguish incompatible native feature sets in wheel names.
    variant = features[-1]
    # Package metadata uses PEP 440; native identity keeps the exact engine SemVer.
    wheel_version = str(Version(f"{version}+{variant}"))
    build_info = {
        "engine_version": version,
        "version": wheel_version,
        "variant": variant,
        "features": features,
        "target": target,
    }
    (package / "_build.json").write_text(json.dumps(build_info, indent=2) + "\n")
    reference = Path(__file__).with_name("reference.py")
    shutil.copyfile(reference, package / "example.py")
    description = ast.get_docstring(ast.parse(reference.read_text()))
    (args.destination / "pyproject.toml").write_text(
        '[build-system]\nrequires = ["setuptools>=77", "wheel>=0.45"]\n'
        'build-backend = "setuptools.build_meta"\n\n'
        f'[project]\nname = "terminal-engine-bindings"\nversion = "{wheel_version}"\n'
        'description = "UniFFI local PTY and optional authenticated remote terminal clients"\n'
        f'readme = {{text = {json.dumps(description)}, content-type = "text/plain"}}\n'
        'requires-python = ">=3.10"\nlicense = "MIT OR Apache-2.0"\n'
        'license-files = ["LICENSE-MIT", "LICENSE-APACHE", "notices/**/*", "notices/*"]\n'
        'keywords = ["terminal", "pty", "uniffi", "remote"]\n'
        'classifiers = ["Programming Language :: Python :: 3", '
        '"Operating System :: POSIX :: Linux", "Operating System :: MacOS"]\n\n'
        "[project.urls]\n"
        'Repository = "https://github.com/reyamira/terminal-engine"\n'
        'Issues = "https://github.com/reyamira/terminal-engine/issues"\n\n'
        '[project.scripts]\nterminal-engine-example = "terminal_engine_bindings.example:main"\n\n'
        '[tool.setuptools]\npackages = ["terminal_engine_bindings"]\n'
        "include-package-data = false\n\n"
        "[tool.setuptools.package-data]\n"
        'terminal_engine_bindings = ["*.so", "*.dylib", "_build.json"]\n'
    )
    # UniFFI uses ctypes, not a CPython extension. The wheel is platform-specific,
    # but independent of the CPython minor version and ABI.
    (args.destination / "setup.py").write_text(
        "from setuptools import Distribution, setup\n"
        "from setuptools.command.bdist_wheel import bdist_wheel\n"
        "class BinaryDistribution(Distribution):\n"
        "    def has_ext_modules(self):\n        return True\n"
        "class CtypesWheel(bdist_wheel):\n"
        "    def get_tag(self):\n"
        "        _, _, platform = super().get_tag()\n"
        f"        platform = {target['platform'].replace('-', '_').replace('.', '_')!r}\n"
        '        return "py3", "none", platform\n'
        'setup(distclass=BinaryDistribution, cmdclass={"bdist_wheel": CtypesWheel})\n'
    )
    print(args.destination.resolve())


if __name__ == "__main__":
    main()
