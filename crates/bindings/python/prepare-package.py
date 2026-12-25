"""Prepare a Linux x86-64 wheel project from a generated client and its library."""

import argparse
import ast
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys

from packaging.version import Version

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "c"))
from native_package import copy_record, record_build

LIBRARY = "libterminal_engine_bindings.so"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("generated", type=Path, help="output of generate-bindings.sh for Python")
    parser.add_argument("destination", type=Path)
    parser.add_argument("--from", dest="origin", type=Path, metavar="LIBRARY",
                        help="the library inside an extracted SDK that was copied, instead of a new build")
    parser.add_argument("--profile", default="release", help="Cargo profile of a new build")
    args = parser.parse_args()
    library = args.generated / LIBRARY
    schema = (args.generated / "_schema.json").read_bytes()
    features = json.loads(schema)["features"]
    try:
        if args.origin:
            native = copy_record(args.origin.resolve(strict=True).parents[1], args.destination)
        else:
            native = record_build(library, args.destination, features, args.profile)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.error(str(error))
    if native["features"] != features:
        parser.error("Native library features do not match the generated API")
    package = args.destination / "terminal_engine_bindings"
    for stale in (package, args.destination / "build",
                  args.destination / "terminal_engine_bindings.egg-info"):
        if stale.exists():
            shutil.rmtree(stale)
    package.mkdir(parents=True)
    source = (args.generated / "terminal_engine_bindings.py").read_text()
    statements = ast.parse(source).body
    prologue = max(
        (node.end_lineno for node in statements
         if isinstance(node, ast.ImportFrom) and node.module == "__future__"),
        default=0,
    )
    lines = source.splitlines(keepends=True)
    (package / "_schema.json").write_bytes(schema)
    (package / "__init__.py").write_text(
        "".join(lines[:prologue])
        + "\nfrom ._runtime import validate_library as _validate_library\n"
        "_wheel = _validate_library()\n" + "".join(lines[prologue:])
        + "\nfrom ._runtime import validate_api as _validate_api\n"
        "_validate_api(_wheel, native_build_info())\n"
        "del _wheel, _validate_library, _validate_api\n"
    )
    shutil.copyfile(Path(__file__).with_name("runtime.py"), package / "_runtime.py")
    shutil.copyfile(library, package / LIBRARY)
    version = native["version"]
    # Local versions distinguish different native feature sets in wheel names.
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
        "schema_sha256": hashlib.sha256(schema).hexdigest(),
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
        'classifiers = ["Programming Language :: Python :: 3", "Operating System :: POSIX :: Linux"]\n\n'
        "[project.urls]\n"
        'Repository = "https://github.com/reyamira/terminal-engine"\n'
        'Issues = "https://github.com/reyamira/terminal-engine/issues"\n\n'
        '[project.scripts]\nterminal-engine-example = "terminal_engine_bindings.example:main"\n\n'
        '[tool.setuptools]\npackages = ["terminal_engine_bindings"]\n'
        "include-package-data = false\n\n"
        "[tool.setuptools.package-data]\n"
        'terminal_engine_bindings = ["*.so", "_build.json", "_schema.json"]\n'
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
