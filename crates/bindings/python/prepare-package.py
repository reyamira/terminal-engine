"""Prepare an installable package from UniFFI output and a real shared library."""

import ast
import argparse
import json
from pathlib import Path
import shutil
import subprocess
import sys


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("generated", type=Path)
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    library_name = {
        "linux": "libterminal_engine_bindings.so",
        "darwin": "libterminal_engine_bindings.dylib",
    }.get(sys.platform)
    if library_name is None:
        parser.error("Only Linux and macOS are supported")
    module = args.generated / "terminal_engine_bindings.py"
    library = args.generated / library_name
    if not module.is_file() or not library.is_file():
        parser.error("Generate Python bindings with their shared library first")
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
    package.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(module, package / "__init__.py")
    # Dereference the generator's symlink. Wheels must work without the checkout.
    shutil.copyfile(library, package / library_name)
    bindings_root = Path(__file__).resolve().parents[1]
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
    # Derive the variant from the generated API, including when --library is used.
    # Local versions distinguish incompatible native feature sets in wheel names.
    variant = features[-1]
    wheel_version = f"{version}+{variant}"
    build_info = {
        "engine_version": version,
        "version": wheel_version,
        "variant": variant,
        "features": features,
    }
    (package / "_build.json").write_text(json.dumps(build_info, indent=2) + "\n")
    reference = Path(__file__).with_name("reference.py")
    shutil.copyfile(reference, package / "example.py")
    description = ast.get_docstring(ast.parse(reference.read_text()))
    for name in ("LICENSE-MIT", "LICENSE-APACHE"):
        shutil.copyfile(bindings_root / name, args.destination / name)
    notices = args.destination / "notices"
    shutil.copytree(
        bindings_root.parent / "native/libghostty-vt-sys/licenses",
        notices,
        dirs_exist_ok=True,
    )
    resources = bindings_root.parents[1] / "resources/ghostty"
    for name in ("NOTICE.txt", "NOTICE-dependencies.txt"):
        shutil.copyfile(resources / name, notices / name)
    (args.destination / "pyproject.toml").write_text(
        '[build-system]\nrequires = ["setuptools>=77", "wheel>=0.45"]\n'
        'build-backend = "setuptools.build_meta"\n\n'
        f'[project]\nname = "terminal-engine-bindings"\nversion = "{wheel_version}"\n'
        'description = "UniFFI local PTY and optional authenticated remote terminal clients"\n'
        f'readme = {{text = {json.dumps(description)}, content-type = "text/plain"}}\n'
        'requires-python = ">=3.10"\nlicense = "MIT OR Apache-2.0"\n'
        'license-files = ["LICENSE-MIT", "LICENSE-APACHE", "notices/*"]\n'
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
        '        return "py3", "none", platform\n'
        'setup(distclass=BinaryDistribution, cmdclass={"bdist_wheel": CtypesWheel})\n'
    )
    print(args.destination.resolve())


if __name__ == "__main__":
    main()
