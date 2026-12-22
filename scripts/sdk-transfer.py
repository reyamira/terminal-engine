#!/usr/bin/env python3
"""Transfer SDK trees between jobs without losing executable bits or symlinks."""

import argparse
import hashlib
from pathlib import Path
import tarfile
import tempfile


def pack(directory, archive):
    directory = directory.resolve(strict=True)
    if not directory.is_dir() or archive.resolve().is_relative_to(directory):
        raise ValueError("Expected an input directory and an archive outside it")
    with tarfile.open(archive, "x:gz", compresslevel=1) as tar:
        for path in sorted(directory.iterdir()):
            tar.add(path, arcname=path.name)
    with archive.open("rb") as source:
        print(hashlib.file_digest(source, "sha256").hexdigest())


def unpack(archive, destination, expected):
    if destination.exists() or destination.is_symlink():
        raise ValueError(f"Destination already exists: {destination}")
    with archive.open("rb") as source:
        if hashlib.file_digest(source, "sha256").hexdigest() != expected:
            raise ValueError("Archive SHA-256 mismatch")
        source.seek(0)
        with tarfile.open(fileobj=source, mode="r:gz") as tar, tempfile.TemporaryDirectory(dir=destination.parent) as tmp:
            # The data filter rejects escaping links and special files. Make the
            # tree available to the next step only after successful extraction.
            tree = Path(tmp) / "tree"
            tree.mkdir()
            tar.extractall(tree, filter="data")
            tree.rename(destination)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    command = commands.add_parser("pack", help="archive directory contents and print SHA-256")
    command.add_argument("directory", type=Path)
    command.add_argument("archive", type=Path)
    command = commands.add_parser("unpack", help="verify the producer digest before extraction")
    command.add_argument("archive", type=Path)
    command.add_argument("destination", type=Path)
    command.add_argument("sha256")
    args = parser.parse_args()
    try:
        if args.command == "pack":
            pack(args.directory, args.archive)
        else:
            unpack(args.archive, args.destination, args.sha256)
    except (OSError, ValueError, tarfile.TarError) as error:
        parser.exit(1, f"sdk-transfer: {error}\n")


if __name__ == "__main__":
    main()
