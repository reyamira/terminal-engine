#!/usr/bin/env python3
"""Validate local or imported browser archives without rebuilding or publishing."""

import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile

sys.dont_write_bytecode = True
from browser_package import validate_archive

TARGET = "x86_64-unknown-linux-gnu"
GLIBC = "2.28"


def digest_file(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def checksum_entries(text):
    entries = {}
    for line in text.splitlines():
        match = re.fullmatch(r"([a-f0-9]{64})  (.+)", line)
        if not match:
            raise ValueError("Invalid browser checksum entry")
        checksum, name = match.groups()
        path = PurePosixPath(name)
        if path.is_absolute() or ".." in path.parts or path.as_posix() != name or name in entries:
            raise ValueError(f"Unsafe or duplicate browser checksum path: {name}")
        entries[name] = checksum
    return entries


def host_files(archive, prefix):
    files = {}
    seen = set()
    for entry in archive.getmembers():
        path = PurePosixPath(entry.name)
        if (path.is_absolute() or ".." in path.parts or not path.parts or path.parts[0] != prefix
                or path.as_posix() != entry.name.rstrip("/")
                or not (entry.isfile() or entry.isdir()) or path in seen):
            raise ValueError(f"Unsafe or duplicate browser host member: {entry.name}")
        seen.add(path)
        if entry.isfile():
            files[path.relative_to(prefix).as_posix()] = entry
    return files


def check_elf(path):
    with path.open("rb") as stream:
        header = stream.read(20)
    if (header[:6] != b"\x7fELF\x02\x01" or header[18:20] != b"\x3e\x00"):
        raise ValueError(f"Expected an x86_64 ELF binary: {path.name}")
    env = {**os.environ, "LC_ALL": "C"}
    dynamic = subprocess.check_output(["readelf", "-dW", str(path)], text=True, env=env)
    if re.search(r"\((?:RPATH|RUNPATH)\)", dynamic):
        raise ValueError(f"Unexpected runtime search path in {path.name}")
    versions = subprocess.check_output(["readelf", "-VW", str(path)], text=True, env=env)
    required = [tuple(map(int, version.split(".")))
                for version in re.findall(r"GLIBC_([0-9.]+)", versions)]
    if not required or max(required) > (2, 28):
        raise ValueError(f"Browser binary does not meet glibc {GLIBC}: {path.name}")


def validate_output(directory, commit, version):
    """Return digests for the exact three validated public browser release files."""
    directory = Path(directory)
    if not re.fullmatch(r"[a-f0-9]{40}", commit):
        raise ValueError("Expected a full Git source commit")
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?", version):
        raise ValueError("Expected a release version")
    prefix = f"terminal-engine-browser-host-{version}-{TARGET}-glibc{GLIBC}"
    sdk_name = f"reyamira-terminal-engine-{version}.tgz"
    host_name = prefix + ".tar.gz"
    sums_name = prefix + "-SHA256SUMS"
    expected = {sdk_name, host_name, sums_name}
    if directory.is_symlink() or {path.name for path in directory.iterdir()} != expected:
        raise ValueError("Browser export must contain exactly the SDK, host archive and checksum file")
    if any((directory / name).is_symlink() or not (directory / name).is_file() for name in expected):
        raise ValueError("Browser export must contain regular files only")
    digests = {name: digest_file(directory / name) for name in sorted(expected)}
    sums = checksum_entries((directory / sums_name).read_text())
    if sums != {name: digests[name] for name in (sdk_name, host_name)}:
        raise ValueError("Browser outer checksums do not match both archives")
    validate_archive(directory / sdk_name, version)
    with tarfile.open(directory / host_name, "r:gz") as archive:
        files = host_files(archive, prefix)
        binaries = {f"bin/terminal-engine-browser-{suffix}" for suffix in ("host", "iroh")}
        if not (binaries | {"BUILD.json", "PLATFORM.txt", "SHA256SUMS"}) <= files.keys():
            raise ValueError("Incomplete browser host archive")
        with archive.extractfile(files["BUILD.json"]) as stream:
            build = json.load(stream)
        if (not isinstance(build, dict) or build.get("source_commit") != commit
                or build.get("source_dirty") is not False
                or build.get("glibc_baseline") != GLIBC or build.get("target") != TARGET
                or build.get("features") != ["bundled-assets", "iroh"]
                or build.get("sdk") != {"name": "@reyamira/terminal-engine", "version": version,
                                        "tarball": sdk_name}):
            raise ValueError("Browser archive source, SDK or glibc provenance differs from the requested release")
        with archive.extractfile(files["SHA256SUMS"]) as stream:
            internal = checksum_entries(stream.read().decode())
        if internal.keys() != files.keys() - {"SHA256SUMS"}:
            raise ValueError("Browser host checksums must cover every payload file")
        with tempfile.TemporaryDirectory(prefix="terminal-engine-browser-validate-") as temporary:
            for name, checksum in internal.items():
                with archive.extractfile(files[name]) as stream:
                    if hashlib.file_digest(stream, "sha256").hexdigest() != checksum:
                        raise ValueError(f"Browser host checksum mismatch: {name}")
                if name in binaries:
                    path = Path(temporary) / PurePosixPath(name).name
                    with archive.extractfile(files[name]) as source, path.open("wb") as destination:
                        shutil.copyfileobj(source, destination)
                    check_elf(path)
    return digests


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    validate = commands.add_parser("validate", help="check exact public archives without executing their binaries")
    validate.add_argument("directory", type=Path)
    validate.add_argument("--commit", required=True)
    validate.add_argument("--version", required=True)
    args = parser.parse_args()
    try:
        print(json.dumps(validate_output(args.directory, args.commit, args.version), sort_keys=True))
    except (OSError, ValueError, KeyError, tarfile.TarError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Browser validation failed: {error}\n")


if __name__ == "__main__":
    main()
