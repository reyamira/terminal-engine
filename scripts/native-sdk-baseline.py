#!/usr/bin/env python3
"""Seal compiled SDK clients, and save or open a baseline archive of them.

A baseline holds one native SDK (header, schema, library and C proofs) and one
compiled client for each language. ARCHIVE.sha256 must stay next to ARCHIVE.
Open runs nothing, but the clients are executables. Only replay trusted files.
"""

import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import sys
import tarfile
import tempfile

# Increase this when a saved replay.sh needs a different environment.
FORMAT = 1
NAME = "terminal-engine-sdk-baseline"
# replay-native-client.sh installs the library under test here in every client.
SLOT = Path("lib/libterminal_engine_interop.so.1")
CLIENT_FILES = ("replay.sh", "schema.json")
CHECKOUT = Path(__file__).resolve().parents[1]

CACHES = {"__pycache__", ".build", ".cache", ".git", ".gradle", ".npm", ".nuget", ".swiftpm"}
SECRET_NAMES = {".env", ".netrc", ".npmrc", ".pypirc"}
SECRET_SUFFIXES = {".key", ".p12", ".pem", ".pfx"}
PRIVATE_KEY = re.compile(rb"-----BEGIN [A-Z ]*PRIVATE KEY-----")


def files(tree):
    return [path for path in sorted(tree.rglob("*")) if path.is_file() and not path.is_symlink()]


def inspect(tree, *local_paths):
    """Reject content that must not leave this host. SLOT is a public SDK library."""
    forbidden = [os.fsencode(path) for path in (CHECKOUT, *local_paths)]
    for path in sorted(tree.rglob("*")):
        name = path.relative_to(tree)
        if CACHES.intersection(name.parts):
            raise SystemExit(f"Cache in SDK files: {path}")
        if path.is_symlink():
            target = os.readlink(path)
            resolved = Path(os.path.normpath(path.parent / target))
            if os.path.isabs(target) or not resolved.is_relative_to(tree):
                raise SystemExit(f"Link leaves the SDK files: {path} -> {target}")
        elif path.is_file() and name != SLOT:
            if path.name in SECRET_NAMES or path.suffix in SECRET_SUFFIXES:
                raise SystemExit(f"Possible secret in SDK files: {path}")
            data = path.read_bytes()
            if PRIVATE_KEY.search(data):
                raise SystemExit(f"Private key in SDK files: {path}")
            for local in forbidden:
                if local in data:
                    raise SystemExit(f"{path} contains the local path {os.fsdecode(local)}")


def require_client(client):
    for name in CLIENT_FILES:
        if not (client / name).is_file():
            raise SystemExit(f"Incomplete SDK client: missing {client / name}")


def seal(output):
    """Move OUTPUT/build/client to OUTPUT/client and delete everything else that built it."""
    output = output.resolve()
    build, client = output / "build", output / "client"
    require_client(build / "client")
    os.rename(build / "client", client)
    shutil.rmtree(build)
    # Linkers and Go record the build directory. Keep the length, so that no
    # offset changes. A runtime search path then stays inside the client.
    local = os.fsencode(build)
    neutral = b"$ORIGIN".ljust(len(local), b"/")
    for path in files(client):
        data = path.read_bytes()
        if data.startswith(b"\x7fELF") and local in data:
            path.write_bytes(data.replace(local, neutral))
    inspect(client, output)


def checksums(tree):
    lines = []
    for path in files(tree):
        name = path.relative_to(tree).as_posix()
        if name != "SHA256SUMS":
            with path.open("rb") as stream:
                lines.append(f"{hashlib.file_digest(stream, 'sha256').hexdigest()}  {name}\n")
    return "".join(lines)


def host():
    return f"{sys.platform}-{platform.machine()}"


def glibc():
    # The result is, for example, "glibc 2.39".
    return os.confstr("CS_GNU_LIBC_VERSION").split()[1]


def sidecar(archive):
    return archive.with_name(archive.name + ".sha256")


def normalize(info):
    info.uid = info.gid = info.mtime = 0
    info.uname = info.gname = ""
    return info


def save(sdk, checks, output, languages):
    output = Path(os.path.abspath(output))
    for path in (output, sidecar(output)):
        if os.path.lexists(path):
            raise SystemExit(f"Refusing to replace a saved baseline: {path}")
    inspect(sdk, checks)
    pkgconfig = (sdk / "lib/pkgconfig/terminal-engine.pc").read_text()
    version = re.search(r"^Version:\s*(\S+)\s*$", pkgconfig, re.MULTILINE)[1]
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".sdk-baseline.", dir=output.parent) as temporary:
        stage = Path(temporary)
        tree = stage / NAME
        shutil.copytree(sdk, tree / "sdk", symlinks=True)
        for language in languages:
            client = checks / language / "client"
            require_client(client)
            inspect(client, checks)
            shutil.copytree(client, tree / "clients" / language, symlinks=True)
            # The last check left its own library here. Replay installs another.
            (tree / "clients" / language / SLOT).unlink()
        (tree / "baseline.json").write_text(json.dumps({
            "format": FORMAT, "host": host(), "glibc": glibc(),
            "version": version, "languages": sorted(languages),
        }, indent=2) + "\n")
        (tree / "SHA256SUMS").write_text(checksums(tree))
        archive = stage / output.name
        with archive.open("wb") as raw:
            with gzip.GzipFile(filename="", mode="wb", compresslevel=6, fileobj=raw, mtime=0) as packed:
                with tarfile.open(fileobj=packed, mode="w|", format=tarfile.PAX_FORMAT) as tar:
                    for path in [tree, *sorted(tree.rglob("*"))]:
                        tar.add(path, path.relative_to(stage), recursive=False, filter=normalize)
        with archive.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        line = f"{digest}  {output.name}\n"
        sidecar(archive).write_text(line)
        # An archive at its final path always has its checksum.
        os.replace(sidecar(archive), sidecar(output))
        os.replace(archive, output)
    print(line, end="")


def open_baseline(archive, destination):
    """Verify ARCHIVE, extract it to the new DESTINATION and print the baseline directory."""
    if not archive.is_file() or not sidecar(archive).is_file():
        raise SystemExit(f"A baseline needs both {archive} and {sidecar(archive)}")
    fields = sidecar(archive).read_text().split()
    with archive.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    if fields[:1] != [digest]:
        raise SystemExit(f"Baseline checksum mismatch: {archive}")
    destination.mkdir()
    with tarfile.open(archive, "r:gz") as tar:
        tar.extractall(destination, filter="data")
    tree = destination / NAME
    if not (tree / "baseline.json").is_file():
        raise SystemExit(
            f"{archive} has no saved language clients. For a plain C SDK archive, extract it "
            "and use crates/c/run-proof.sh --baseline."
        )
    info = json.loads((tree / "baseline.json").read_text())
    if info["format"] != FORMAT:
        raise SystemExit(f"Unsupported baseline format {info['format']}; expected {FORMAT}")
    if info["host"] != host():
        raise SystemExit(f"Baseline clients need {info['host']}, not {host()}")
    if tuple(map(int, glibc().split("."))) < tuple(map(int, info["glibc"].split("."))):
        raise SystemExit(f"Baseline clients need glibc {info['glibc']} or newer, not {glibc()}")
    if checksums(tree) != (tree / "SHA256SUMS").read_text():
        raise SystemExit(f"Baseline files do not match SHA256SUMS: {archive}")
    saved = sorted(path.name for path in (tree / "clients").iterdir())
    if not saved or saved != info["languages"]:
        raise SystemExit(f"Baseline clients do not match its languages: {saved}")
    for language in saved:
        require_client(tree / "clients" / language)
    print(tree)


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    command = commands.add_parser("seal", help="make OUTPUT/build/client independent of its build")
    command.add_argument("output", type=Path)
    command = commands.add_parser("save", help="write ARCHIVE from checked clients")
    command.add_argument("sdk", type=Path)
    command.add_argument("checks", type=Path, help="directory with LANGUAGE/client directories")
    command.add_argument("archive", type=Path)
    command.add_argument("languages", nargs="+")
    command = commands.add_parser("open", help="verify and extract ARCHIVE")
    command.add_argument("archive", type=Path)
    command.add_argument("destination", type=Path)
    args = parser.parse_args()
    if args.command == "seal":
        seal(args.output)
    elif args.command == "save":
        save(args.sdk.resolve(), args.checks.resolve(), args.archive, args.languages)
    else:
        open_baseline(args.archive, args.destination)


if __name__ == "__main__":
    main()
