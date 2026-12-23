"""Prepare a host-native wheel project from a generated client and its library."""

import ast
import argparse
import json
import hashlib
from pathlib import Path
import shutil
import subprocess
import sys

from packaging.version import Version

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
from native_package import add_origin, prepare, sdk_is_stable


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("generated", type=Path)
    parser.add_argument("destination", type=Path)
    add_origin(parser)
    args = parser.parse_args()
    sdk = args.origin.resolve().parent.parent if args.origin else None
    if sdk and (sdk / "BUILD.json").is_file():
        subprocess.run(["sha256sum", "--check", "--quiet", "SHA256SUMS"],
                       cwd=sdk, check=True)
    library_name = {
        "linux": "libterminal_engine_bindings.so",
        "darwin": "libterminal_engine_bindings.dylib",
    }.get(sys.platform)
    if library_name is None:
        parser.error("Only Linux and macOS are supported")
    module = args.generated / "terminal_engine_bindings.py"
    library = args.generated / library_name
    if not library.is_file() or not module.is_file():
        parser.error("Generate bindings with their shared library first")
    try:
        native = prepare(library, args.destination, args.origin, args.profile)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.error(str(error))
    source = module.read_text()
    statements = ast.parse(source).body
    declarations = {
        node.name
        for node in statements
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
    prologue = max(
        (node.end_lineno for node in statements
         if isinstance(node, ast.ImportFrom) and node.module == "__future__"),
        default=0,
    )
    lines = source.splitlines(keepends=True)
    if native["features"] != features:
        parser.error("Native library features do not match the generated API")
    schema_tool = Path(__file__).resolve().parents[2] / "c/schema.py"
    if sdk and (sdk / "BUILD.json").is_file():
        subprocess.run([sys.executable, "-I", str(schema_tool), "check",
                        str(library), str(sdk / "schema.json")], check=True,
                       stdout=subprocess.DEVNULL)
    subprocess.run([sys.executable, "-I", str(schema_tool), "dump",
                    str(library), str(package / "_schema.json")], check=True)
    (package / "__init__.py").write_text(
        "".join(lines[:prologue])
        + "\nfrom ._runtime import validate_library as _validate_library\n"
        "_wheel = _validate_library()\n" + "".join(lines[prologue:])
        + "\nfrom ._runtime import validate_api as _validate_api\n"
        "_validate_api(_wheel, native_build_info())\n"
        "del _wheel, _validate_library, _validate_api\n"
    )
    shutil.copyfile(Path(__file__).with_name("runtime.py"), package / "_runtime.py")
    # Dereference the generator's symlink. Wheels must work without the checkout.
    shutil.copyfile(library, package / library_name)
    version = native["version"]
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
        "target": native["target"],
        "source": native["source"],
        "schema_sha256": hashlib.sha256((package / "_schema.json").read_bytes()).hexdigest(),
        "distribution_status": "stable" if sdk_is_stable(version) else "preview",
    }
    (package / "_build.json").write_text(json.dumps(build_info, indent=2) + "\n")
    reference = Path(__file__).with_name("reference.py")
    shutil.copyfile(reference, package / "example.py")
    description = ast.get_docstring(ast.parse(reference.read_text()))
    (args.destination / "pyproject.toml").write_text(
        '[build-system]\nrequires = ["setuptools>=77", "wheel>=0.45"]\n'
        'build-backend = "setuptools.build_meta"\n\n'
        f'[project]\nname = "terminal-engine-bindings"\nversion = "{wheel_version}"\n'
        'description = "Terminal Engine local PTY and optional authenticated remote terminal clients"\n'
        f'readme = {{text = {json.dumps(description)}, content-type = "text/plain"}}\n'
        'requires-python = ">=3.10"\nlicense = "MIT OR Apache-2.0"\n'
        'license-files = ["LICENSE-MIT", "LICENSE-APACHE", "notices/**/*", "notices/*"]\n'
        'keywords = ["terminal", "pty", "ctypes", "remote"]\n'
        'classifiers = ["Programming Language :: Python :: 3", '
        + json.dumps("Operating System :: POSIX :: Linux" if sys.platform == "linux"
                     else "Operating System :: MacOS") + "]\n\n"
        "[project.urls]\n"
        'Repository = "https://github.com/reyamira/terminal-engine"\n'
        'Issues = "https://github.com/reyamira/terminal-engine/issues"\n\n'
        '[project.scripts]\nterminal-engine-example = "terminal_engine_bindings.example:main"\n\n'
        '[tool.setuptools]\npackages = ["terminal_engine_bindings"]\n'
        "include-package-data = false\n\n"
        "[tool.setuptools.package-data]\n"
        'terminal_engine_bindings = ["*.so", "*.dylib", "_build.json", "_schema.json"]\n'
    )
    # The SDK uses ctypes, not a CPython extension. The wheel is platform-specific,
    # but independent of the CPython minor version and ABI.
    (args.destination / "setup.py").write_text(
        "from setuptools import Distribution, setup\n"
        "from setuptools.command.bdist_wheel import bdist_wheel\n"
        "class BinaryDistribution(Distribution):\n"
        "    def has_ext_modules(self):\n        return True\n"
        "class CtypesWheel(bdist_wheel):\n"
        "    def get_tag(self):\n"
        f"        platform = {native['target']['platform'].replace('-', '_').replace('.', '_')!r}\n"
        '        return "py3", "none", platform\n'
        'setup(distclass=BinaryDistribution, cmdclass={"bdist_wheel": CtypesWheel})\n'
    )
    print(args.destination.resolve())


if __name__ == "__main__":
    main()
