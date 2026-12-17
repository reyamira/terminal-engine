"""Install one wheel outside the checkout and exercise its real native API.

No index, dependency download, source import, or publication is used. An optional
remote_python executable runs the direct-host contracts and remote reference.
"""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import venv
import zipfile

INSTALLED_CHECK = """
import json
from importlib.metadata import distribution
from pathlib import Path
import sys
import terminal_engine_bindings as te
from terminal_engine_bindings.example import features

root = Path(te.__file__).resolve().parent
assert root.is_relative_to(Path(sys.prefix).resolve()), root
info = features()
assert distribution('terminal-engine-bindings').version == info['version']
assert info['version'] == info['engine_version'] + '+' + info['variant']
expected = ['local']
for feature, symbol in [('remote', 'RemoteClient'), ('device', 'DeviceClient'),
                        ('directory', 'DeviceDirectoryEntry')]:
    if hasattr(te, symbol):
        expected.append(feature)
assert info['features'] == expected, info
assert info['variant'] == expected[-1], info
libraries = list(root.glob('*.so')) + list(root.glob('*.dylib'))
assert len(libraries) == 1 and not libraries[0].is_symlink(), libraries
print(json.dumps({'installed_package': str(root), **info}))
"""


def run(command, directory, environment):
    subprocess.run(command, cwd=directory, env=environment, check=True, timeout=30)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("wheel", type=Path)
    parser.add_argument(
        "--remote-proof",
        type=Path,
        help="Built remote_python direct-host fixture executable",
    )
    parser.add_argument(
        "--device-proof",
        type=Path,
        help="Built terminal-engine-device CLI with device or directory support",
    )
    args = parser.parse_args()
    wheel = args.wheel.resolve(strict=True)
    fixture = args.remote_proof.resolve(strict=True) if args.remote_proof else None
    device_binary = (
        args.device_proof.resolve(strict=True) if args.device_proof else None
    )
    with zipfile.ZipFile(wheel) as archive:
        info = json.loads(archive.read("terminal_engine_bindings/_build.json"))
        wheel_metadata = next(
            name for name in archive.namelist() if name.endswith(".dist-info/WHEEL")
        )
        metadata = archive.read(wheel_metadata).decode()
        if "Root-Is-Purelib: false" not in metadata or "Tag: py3-none-" not in metadata:
            parser.error("Expected a platform-specific, Python ABI-independent wheel")
    if fixture and "remote" not in info["features"]:
        parser.error("--remote-proof requires a remote-enabled wheel")
    if device_binary and "device" not in info["features"]:
        parser.error("--device-proof requires a device-enabled wheel")
    with tempfile.TemporaryDirectory(prefix="terminal-engine-wheel-") as temporary:
        directory = Path(temporary).resolve()
        checkout = Path(__file__).resolve().parents[3]
        if directory.is_relative_to(checkout):
            parser.error("Set TMPDIR to a directory outside the checkout")
        environment = os.environ.copy()
        environment.pop("PYTHONPATH", None)
        environment.pop("PYTHONHOME", None)
        venv_path = directory / "venv"
        venv.EnvBuilder(with_pip=True).create(venv_path)
        python = venv_path / "bin/python"
        environment["PATH"] = (
            str(python.parent) + os.pathsep + environment.get("PATH", "")
        )
        run(
            [
                str(python),
                "-I",
                "-m",
                "pip",
                "install",
                "--no-index",
                "--no-deps",
                str(wheel),
            ],
            directory,
            environment,
        )
        run([str(python), "-I", "-c", INSTALLED_CHECK], directory, environment)
        run(
            [str(python), "-I", "-m", "terminal_engine_bindings.example", "local"],
            directory,
            environment,
        )
        run(
            [str(python.parent / "terminal-engine-example"), "features"],
            directory,
            environment,
        )
        if fixture:
            proof = directory / "remote-proof.py"
            shutil.copyfile(Path(__file__).with_name("remote-proof.py"), proof)
            command = (
                "import json, os, runpy; "
                "options = json.loads(os.environ['TERMINAL_ENGINE_REMOTE_PROOF_OPTIONS']); "
                f"runpy.run_path({str(proof)!r}, run_name='__main__'); "
                "from terminal_engine_bindings.example import remote; "
                "remote(options['observer'])"
            )
            run(
                [str(fixture), str(python), "-I", "-c", command], directory, environment
            )
        if device_binary:
            proof = directory / "device-proof.py"
            shutil.copyfile(Path(__file__).with_name("device-proof.py"), proof)
            run(
                [str(python), "-I", str(proof), str(device_binary)],
                directory,
                environment,
            )
    print(f"Installed wheel verification passed: {wheel.name}")


if __name__ == "__main__":
    main()
