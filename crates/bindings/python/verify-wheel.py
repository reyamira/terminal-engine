"""Install one wheel outside the checkout and exercise its real native API.

No index, dependency download, source import, or publication is used. An optional
remote_python executable runs the direct-host contracts and remote reference.
"""

import argparse
import base64
import csv
from email.parser import BytesParser
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import venv
import zipfile

from packaging.version import Version

INSTALLED_CHECK = """
import json
import hashlib
from importlib.metadata import distribution
from pathlib import Path
import importlib.util
import sys
import terminal_engine_bindings as te
from terminal_engine_bindings.example import features

root = Path(te.__file__).resolve().parent
assert root.is_relative_to(Path(sys.prefix).resolve()), root
assert all(importlib.util.find_spec(name) is None
           for name in ('build', 'setuptools', 'wheel')), 'Consumer environment contains build tools'
info = features()
assert distribution('terminal-engine-bindings').version == info['version']
assert info['version'].endswith('+' + info['variant']), info
assert json.loads(te.native_build_info())['engine_version'] == info['engine_version'], info
expected = ['local']
for feature, symbol in [('remote', 'RemoteClient'), ('device', 'DeviceClient'),
                        ('directory', 'DeviceDirectoryEntry')]:
    if hasattr(te, symbol):
        expected.append(feature)
assert info['features'] == expected, info
assert info['variant'] == expected[-1], info
libraries = list(root.glob('*.so')) + list(root.glob('*.dylib'))
assert len(libraries) == 1 and not libraries[0].is_symlink(), libraries
assert hashlib.sha256(libraries[0].read_bytes()).hexdigest() == info['target']['library_sha256']
assert hashlib.sha256((root / '_schema.json').read_bytes()).hexdigest() == info['schema_sha256']
dist = distribution('terminal-engine-bindings')
files = {str(file) for file in dist.files}
for suffix in ('LICENSE-MIT', 'LICENSE-APACHE', 'notices/native/NOTICE',
               'notices/resources/GHOSTTY-MIT.txt', 'notices/REDISTRIBUTION.txt',
               'notices/license-inventory.json'):
    assert any(file.endswith('.dist-info/licenses/' + suffix) for file in files), suffix
print(json.dumps({'installed_package': str(root), **info}))

# Reject mixed installations before any terminal session can start.
import shutil
import subprocess
import tempfile
with tempfile.TemporaryDirectory(prefix='terminal-engine-mismatch-') as temporary:
    destination = Path(temporary) / 'terminal_engine_bindings'
    shutil.copytree(root, destination)
    manifest = destination / '_build.json'
    original = manifest.read_text()
    def rejected(fragment):
        result = subprocess.run(
            [sys.executable, '-I', '-c',
             'import sys; sys.path.insert(0, sys.argv[1]); import terminal_engine_bindings',
             temporary], capture_output=True, text=True, timeout=10,
        )
        assert result.returncode != 0 and fragment in result.stderr, result.stderr
    mismatched = json.loads(original)
    mismatched['engine_version'] = '0.0.0'
    manifest.write_text(json.dumps(mismatched))
    rejected('native version or features do not match')
    mismatched = json.loads(original)
    mismatched['features'] = ['not-a-native-feature']
    manifest.write_text(json.dumps(mismatched))
    rejected('native version or features do not match')
    if sys.platform == 'linux':
        mismatched = json.loads(original)
        mismatched['target']['minimum_glibc'] = '999.0'
        manifest.write_text(json.dumps(mismatched))
        rejected('requires Linux with glibc 999.0 or newer')
    manifest.write_text(original)
    with (destination / libraries[0].name).open('ab') as library:
        library.write(b'mismatch')
    rejected('native library does not match this wheel')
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
    parser.add_argument(
        "--install-only",
        action="store_true",
        help="Check the archive, its installation and its import, without the API proofs",
    )
    args = parser.parse_args()
    wheel = args.wheel.resolve(strict=True)
    fixture = args.remote_proof.resolve(strict=True) if args.remote_proof else None
    device_binary = (
        args.device_proof.resolve(strict=True) if args.device_proof else None
    )
    with zipfile.ZipFile(wheel) as archive:
        names = archive.namelist()
        if len(names) != len(set(names)) or any(
            name.startswith("/") or ".." in Path(name).parts for name in names
        ):
            parser.error("Wheel contains duplicate or unsafe archive paths")
        info = json.loads(archive.read("terminal_engine_bindings/_build.json"))
        expected_version = str(Version(f"{info['engine_version']}+{info['variant']}"))
        if info["version"] != expected_version:
            parser.error("Wheel version does not match its normalized engine version and variant")
        metadata_paths = [name for name in names if name.endswith(".dist-info/WHEEL")]
        if len(metadata_paths) != 1:
            parser.error("Expected exactly one wheel metadata directory")
        metadata_path = metadata_paths[0]
        dist_info = metadata_path.rsplit("/", 1)[0]
        metadata = BytesParser().parsebytes(archive.read(metadata_path))
        tag = "py3-none-" + info["target"]["platform"].replace("-", "_").replace(".", "_")
        if metadata["Root-Is-Purelib"] != "false" or metadata.get_all("Tag") != [tag]:
            parser.error("Wheel tag does not match its native build target")
        if not wheel.name.endswith("-" + tag + ".whl"):
            parser.error("Wheel filename does not match its native build target")
        project = BytesParser().parsebytes(archive.read(dist_info + "/METADATA"))
        if project["Version"] != info["version"]:
            parser.error("Wheel metadata version does not match its generated API")
        if project["Requires-Python"] != ">=3.10" or project.get_all("Requires-Dist"):
            parser.error("Wheel must require Python 3.10+ without runtime dependencies")
        schema_data = archive.read("terminal_engine_bindings/_schema.json")
        if hashlib.sha256(schema_data).hexdigest() != info["schema_sha256"]:
            parser.error("SDK schema does not match its build input digest")
        if json.loads(schema_data)["features"] != info["features"]:
            parser.error("SDK schema features do not match the wheel")
        library_name = {"linux": "libterminal_engine_bindings.so",
                        "darwin": "libterminal_engine_bindings.dylib"}[info["target"]["os"]]
        library_path = "terminal_engine_bindings/" + library_name
        libraries = [name for name in names if name.endswith((".so", ".dylib"))]
        if libraries != [library_path]:
            parser.error("Expected exactly the target native library")
        if hashlib.sha256(archive.read(library_path)).hexdigest() != info["target"]["library_sha256"]:
            parser.error("Native library does not match its build input digest")
        for suffix in ("LICENSE-MIT", "LICENSE-APACHE", "notices/native/NOTICE",
                       "notices/resources/GHOSTTY-MIT.txt", "notices/REDISTRIBUTION.txt",
                       "notices/license-inventory.json"):
            if dist_info + "/licenses/" + suffix not in names:
                parser.error("Missing redistribution notice: " + suffix)
        inventory = json.loads(archive.read(dist_info + "/licenses/notices/license-inventory.json"))
        if inventory["version"] != info["engine_version"] or inventory["features"] != info["features"]:
            parser.error("License inventory does not describe this native library")
        listed = inventory["rust"] + [notice for row in inventory["cargo"] + inventory["native"]
                                      for notice in row["notices"]]
        missing = [notice for notice in listed if dist_info + "/licenses/notices/" + notice not in names]
        if missing:
            parser.error(f"Missing component notices: {missing}")
        record_path = dist_info + "/RECORD"
        recorded = set()
        for name, digest, size in csv.reader(io.StringIO(archive.read(record_path).decode())):
            if name in recorded or name not in names:
                parser.error("Invalid or duplicate wheel RECORD member")
            recorded.add(name)
            if name == record_path:
                if digest or size:
                    parser.error("RECORD must not hash itself")
                continue
            data = archive.read(name)
            expected = "sha256=" + base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode()
            if digest != expected or size != str(len(data)):
                parser.error("Wheel RECORD digest or size mismatch: " + name)
        if recorded != set(names):
            parser.error("Wheel RECORD does not cover every archive member")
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
        for variable in ("LD_LIBRARY_PATH", "LD_PRELOAD", "DYLD_LIBRARY_PATH",
                         "DYLD_FALLBACK_LIBRARY_PATH", "DYLD_INSERT_LIBRARIES"):
            environment.pop(variable, None)
        venv_path = directory / "venv"
        venv.EnvBuilder(with_pip=True).create(venv_path)
        # Older Python venvs include setuptools. Remove build tools before the
        # offline install to prove this is a binary consumer, not a source build.
        subprocess.run([str(venv_path / "bin/python"), "-I", "-m", "pip",
                        "uninstall", "--yes", "setuptools", "wheel", "build"],
                       cwd=directory, env=environment, check=True, timeout=30,
                       stdout=subprocess.DEVNULL)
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
                "--only-binary=:all:",
                str(wheel),
            ],
            directory,
            environment,
        )
        run([str(python), "-I", "-c", INSTALLED_CHECK], directory, environment)
        if args.install_only:
            print(f"Installed wheel passed without API proofs: {wheel.name}")
            return
        schema = directory / "schema.json"
        schema.write_bytes(schema_data)
        parity = directory / "parity.py"
        shutil.copyfile(Path(__file__).with_name("parity.py"), parity)
        run(
            [str(python), "-I", str(parity), str(schema), str(schema), str(venv_path)],
            directory, environment,
        )
        conformance = directory / "conformance.py"
        shutil.copyfile(Path(__file__).with_name("conformance.py"), conformance)
        fixture_data = directory / "local-pty.tsv"
        shutil.copyfile(Path(__file__).resolve().parents[1] / "conformance/local-pty.tsv",
                        fixture_data)
        environment["TERMINAL_ENGINE_CONFORMANCE_FIXTURE"] = str(fixture_data)
        for name in ("proof.py", "contracts.py"):
            proof = directory / name
            shutil.copyfile(Path(__file__).with_name(name), proof)
            run([str(python), "-I", "-c",
                 "import runpy,sys; sys.path.insert(0,sys.argv[1]); "
                 "path=sys.argv[2]; sys.argv=[path]; "
                 "runpy.run_path(path,run_name='__main__')",
                 str(directory), str(proof)], directory, environment)
        bulk_proof = directory / "bulk-buffer-proof.py"
        shutil.copyfile(Path(__file__).with_name("bulk-buffer-proof.py"), bulk_proof)
        run(
            [str(python), "-I", str(bulk_proof)],
            directory,
            environment,
        )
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
        run(
            [str(python.parent / "terminal-engine-example"), "run",
             "/bin/sh", "-c", "printf packaged-command"],
            directory,
            environment,
        )
        application_proof = directory / "applications.py"
        shutil.copyfile(Path(__file__).with_name("applications.py"), application_proof)
        run([str(python), "-I", str(application_proof)], directory, environment)
        exited = subprocess.run(
            [str(python.parent / "terminal-engine-example"), "run",
             "/bin/sh", "-c", "printf failed-command; exit 7"],
            cwd=directory, env=environment, capture_output=True, text=True, timeout=10,
        )
        if exited.returncode != 7 or "failed-command" not in exited.stdout:
            raise AssertionError("Packaged CLI lost the child exit code or final screen")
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
