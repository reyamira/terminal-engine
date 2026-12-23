#!/usr/bin/env python3
"""Reuse build output of unchanged SDK clients within one pull request.

This is a compiler cache, not evidence that a check passed. A hit only replaces a
build command. Every proof always runs. Any doubt about an entry causes a normal build.

A key covers the inputs, tool versions, settings and runner image. By default it
leaves out BUILD.json and SHA256SUMS: they name the commit and no compiler reads
them. These entries hold only compiler output, for packages that are always rebuilt.
With --exact the key includes both files, the commit and the workflow run. Use it
for output that carries provenance: only a retry of the same run can match.
scripts/native-client-cache.sh is the interface for the client checks.

CACHE/in   verified entries of an earlier run    CACHE/out  entries this run used or made
CACHE/log  one line for each reused compilation
"""

import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import platform
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile
import zlib

SCHEMA = 1
RECEIPT, ARCHIVE = "checkpoint.json", "checkpoint.tar.gz"
# The transport in sdk-pr-artifacts.py has the same limit.
SIZE_LIMIT = 512 * 1024 * 1024
# Archive headers and the receipt also count against the transport limit.
RESERVE = 32 * 1024 * 1024
PROVENANCE = {"BUILD.json", "SHA256SUMS"}
SETTINGS = re.compile(
    r"TE_CI_|GO|CGO_|_?JAVA_|JDK_|KOTLIN|NODE_|NPM_CONFIG_|SWIFT|CLANG|SOURCE_DATE_EPOCH$"
    r"|(?:CPATH|C_INCLUDE_PATH|CPLUS_INCLUDE_PATH|LIBRARY_PATH|CC|CXX|CFLAGS|CXXFLAGS|CPPFLAGS|LDFLAGS)$")
# These name private directories of one run, or the VT build that the library digest covers.
LOCATIONS = {"TE_CI_VT", "GOCACHE", "GOMODCACHE", "GOPATH", "GOTMPDIR", "GOBIN",
             "CLANG_MODULE_CACHE_PATH", "SWIFTPM_MODULECACHE_OVERRIDE"}


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def neutralize(data, build):
    """Replace a build directory in an ELF file. Keep the length, so that no offset changes."""
    local = os.fsencode(build)
    if data.startswith(b"\x7fELF") and local in data:
        return data.replace(local, b"$ORIGIN".ljust(len(local), b"/"))
    return data


def executable(path):
    return bool(path.stat().st_mode & 0o100)


def describe(path, exact):
    """List the content of one input without its location or, unless EXACT, its provenance."""
    ignored = () if exact else PROVENANCE
    if path.is_dir():
        rows = []
        for entry in sorted(path.rglob("*")):
            name = entry.relative_to(path).as_posix()
            if entry.name in ignored:
                continue
            if entry.is_symlink():
                rows.append([name, "link", os.readlink(entry)])
            elif entry.is_file():
                rows.append([name, executable(entry), sha256(entry.read_bytes())])
        return rows
    if path.suffix == ".jar":
        with zipfile.ZipFile(path) as jar:
            return [[item.filename, sha256(jar.read(item))] for item in jar.infolist()
                    if PurePosixPath(item.filename).name not in ignored]
    return [[path.name, executable(path), sha256(path.read_bytes())]]


def cache_key(spec):
    image = [os.environ.get("ImageOS"), os.environ.get("ImageVersion")]
    if not all(image):
        raise ValueError("the runner image has no identity")
    tools = {}
    for command in spec.tool:
        result = subprocess.run(shlex.split(command), stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                stderr=subprocess.STDOUT, check=True, timeout=60)
        tools[command] = sha256(result.stdout)
    identity = {
        "schema": SCHEMA, "label": spec.label, "outputs": spec.output, "image": image,
        "machine": platform.machine(), "tools": tools,
        "origin": [os.environ["GITHUB_RUN_ID"], os.environ["GITHUB_SHA"]] if spec.exact else None,
        "settings": {name: sha256(value.encode()) for name, value in sorted(os.environ.items())
                     if SETTINGS.match(name) and name not in LOCATIONS},
        "inputs": [describe(path, spec.exact) for path in spec.input],
    }
    return sha256(json.dumps(identity, sort_keys=True).encode())


def output_files(base, outputs):
    files = {}
    for output in outputs:
        path = base / output
        found = [path] if path.is_file() else [entry for entry in sorted(path.rglob("*")) if not entry.is_dir()]
        if not found:
            raise ValueError(f"missing compiler output: {output}")
        for entry in found:
            if entry.is_symlink():
                raise ValueError(f"linked compiler output: {entry.name}")
            files[entry.relative_to(base).as_posix()] = entry
    return files


def write_file(path, data, is_executable):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    path.chmod(0o755 if is_executable else 0o644)


def record(cache, key, label, contents):
    """Publish one complete entry. CONTENTS maps names to (bytes, executable)."""
    out = cache / "out"
    if (out / f"{key}.json").exists():
        return
    stage = Path(tempfile.mkdtemp(prefix=".entry.", dir=out))
    for name, (data, is_executable) in contents.items():
        write_file(stage / name, data, is_executable)
    stage.rename(out / key)
    metadata = {"label": label, "files": {name: {"sha256": sha256(data), "executable": is_executable}
                                          for name, (data, is_executable) in contents.items()}}
    # An entry with metadata is always complete.
    (out / f"{key}.json").write_text(json.dumps(metadata))


def store(cache, key, spec):
    contents = {}
    for name, path in output_files(spec.base, spec.output).items():
        data = path.read_bytes()
        if spec.neutral:
            data = neutralize(data, spec.neutral)
            if os.fsencode(spec.neutral) in data:
                raise ValueError(f"compiler output names its build directory: {name}")
        contents[name] = data, executable(path)
    record(cache, key, spec.label, contents)


def restore(cache, key, spec):
    entry = cache / "in" / key
    if not entry.is_dir():
        return False
    files = output_files(entry, spec.output)
    if len(files) != sum(1 for path in entry.rglob("*") if path.is_file()):
        raise ValueError("the entry has unexpected files")
    contents = {name: (path.read_bytes(), executable(path)) for name, path in files.items()}
    for name, (data, is_executable) in contents.items():
        write_file(spec.base / name, data, is_executable)
    record(cache, key, spec.label, contents)
    with (cache / "log").open("a") as log:
        log.write(f"REUSED build output: {spec.label}\n")
    return True


def open_checkpoint(directory, cache):
    """Verify every byte of an earlier checkpoint before any entry becomes visible."""
    receipt = json.loads((directory / RECEIPT).read_text())
    if receipt["schema"] != SCHEMA:
        raise ValueError("unsupported checkpoint schema")
    expected = {}
    for key, entry in receipt["entries"].items():
        if not re.fullmatch(r"[0-9a-f]{64}", key):
            raise ValueError("invalid entry key")
        for name, file in entry["files"].items():
            path = PurePosixPath(name)
            if path.is_absolute() or ".." in path.parts or path.as_posix() != name or name == ".":
                raise ValueError("invalid entry file name")
            expected[f"entries/{key}/{name}"] = f"{key}/{name}", file
    stage = Path(tempfile.mkdtemp(prefix=".in.", dir=cache))
    try:
        total = 0
        with tarfile.open(directory / ARCHIVE, "r|gz") as archive:
            for member in archive:
                # pop() also rejects a repeated member.
                target, file = expected.pop(member.name)
                total += member.size
                if not member.isreg() or total > SIZE_LIMIT:
                    raise ValueError("invalid checkpoint member")
                data = archive.extractfile(member).read()
                if sha256(data) != file["sha256"]:
                    raise ValueError("checkpoint file digest mismatch")
                write_file(stage / target, data, file["executable"] is True)
        if expected:
            raise ValueError("the checkpoint is incomplete")
        stage.rename(cache / "in")
    except BaseException:
        shutil.rmtree(stage, ignore_errors=True)
        raise


def export(cache, destination, languages):
    """Save the entries of the languages that passed. Make no directory if there are none."""
    entries, total = {}, 0
    found = [(path.stem, json.loads(path.read_text())) for path in sorted((cache / "out").glob("*.json"))]
    sizes = {key: sum((cache / "out" / key / name).stat().st_size for name in entry["files"])
             for key, entry in found}
    # If the limit is too low for all entries, keep as many as possible.
    for key, entry in sorted(found, key=lambda item: sizes[item[0]]):
        if entry["label"].split("/")[0] in languages and total + sizes[key] <= SIZE_LIMIT - RESERVE:
            entries[key] = entry
            total += sizes[key]
    if not entries:
        print("SDK client cache: no reusable build output", file=sys.stderr)
        return
    files = [(f"entries/{key}/{name}", cache / "out" / key / name, file["executable"])
             for key, entry in entries.items() for name, file in sorted(entry["files"].items())]
    destination.parent.mkdir(parents=True, exist_ok=True)
    stage = Path(tempfile.mkdtemp(prefix=".checkpoint.", dir=destination.parent))
    try:
        with (stage / ARCHIVE).open("wb") as raw:
            with gzip.GzipFile(filename="", mode="wb", compresslevel=1, fileobj=raw, mtime=0) as packed:
                with tarfile.open(fileobj=packed, mode="w|", format=tarfile.PAX_FORMAT) as archive:
                    for name, path, is_executable in files:
                        member = tarfile.TarInfo(name)
                        member.size = path.stat().st_size
                        member.mode = 0o755 if is_executable else 0o644
                        with path.open("rb") as stream:
                            archive.addfile(member, stream)
        if (stage / ARCHIVE).stat().st_size > SIZE_LIMIT:
            raise ValueError("the checkpoint archive is too large to save")
        (stage / RECEIPT).write_text(json.dumps({"schema": SCHEMA, "entries": entries}, indent=2) + "\n")
        stage.chmod(0o755)
        stage.rename(destination)
    except BaseException:
        shutil.rmtree(stage, ignore_errors=True)
        raise
    print(f"SDK client cache: saved {len(entries)} compilations", file=sys.stderr)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("cache", type=Path)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("open", help="verify and import a checkpoint").add_argument("directory", type=Path)
    command = commands.add_parser("export", help="save the output of the passed languages")
    command.add_argument("destination", type=Path)
    command.add_argument("languages", nargs="*")
    for name in ("key", "restore", "store"):
        command = commands.add_parser(name)
        if name != "key":
            command.add_argument("key")
        command.add_argument("--label", required=True, help="LANGUAGE/STEP")
        command.add_argument("--base", type=Path, required=True, help="directory of the outputs")
        command.add_argument("--output", action="append", required=True, help="file or directory in BASE")
        command.add_argument("--input", type=Path, action="append", required=True)
        command.add_argument("--tool", action="append", default=[], help="command that prints a tool version")
        command.add_argument("--neutral", type=Path, help="build directory to remove from ELF outputs")
        command.add_argument("--exact", action="store_true", help="match only this commit and workflow run")
    args = parser.parse_args()
    try:
        if args.command == "open":
            open_checkpoint(args.directory, args.cache)
        elif args.command == "export":
            export(args.cache, args.destination, set(args.languages))
        elif args.command == "key":
            print(cache_key(args))
        elif args.command == "store":
            store(args.cache, args.key, args)
        elif not restore(args.cache, args.key, args):
            return 1
    except (OSError, EOFError, ValueError, LookupError, TypeError, AttributeError, subprocess.SubprocessError,
            tarfile.TarError, zipfile.BadZipFile, zlib.error) as error:
        print(f"SDK client cache: {args.command} failed: {error!r}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
