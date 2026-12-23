#!/usr/bin/env python3
"""Keep unchanged native build inputs in place without trusting their timestamps."""
import argparse
import filecmp
import os
from pathlib import Path
import shutil
import stat
import tempfile


def _remove(path):
    if path.is_dir() and not path.is_symlink():
        shutil.rmtree(path)
    else:
        path.unlink()


def _sync_directory(source, destination):
    if destination.is_symlink() or (destination.exists() and not destination.is_dir()):
        _remove(destination)
    destination.mkdir(exist_ok=True)
    mode = stat.S_IMODE(source.stat().st_mode)
    if stat.S_IMODE(destination.stat().st_mode) != mode:
        destination.chmod(mode)
    names = set()
    for entry in source.iterdir():
        names.add(entry.name)
        target = destination / entry.name
        source_mode = entry.lstat().st_mode
        if stat.S_ISDIR(source_mode):
            _sync_directory(entry, target)
            continue
        target_mode = target.lstat().st_mode if target.exists() or target.is_symlink() else 0
        if stat.S_ISLNK(source_mode):
            link = os.readlink(entry)
            if stat.S_ISLNK(target_mode) and os.readlink(target) == link:
                continue
        elif stat.S_ISREG(source_mode):
            if (stat.S_ISREG(target_mode)
                    and stat.S_IMODE(source_mode) == stat.S_IMODE(target_mode)
                    and filecmp.cmp(entry, target, shallow=False)):
                continue
        else:
            raise ValueError(f"Unsupported source input: {entry}")
        # A mode-only change also gets a new inode and mtime. Commit timestamps
        # cannot safely invalidate Cargo when a build moves from A to B to A.
        descriptor, temporary_name = tempfile.mkstemp(prefix=".te-sync-", dir=destination)
        os.close(descriptor)
        temporary = Path(temporary_name)
        try:
            if stat.S_ISLNK(source_mode):
                temporary.unlink()
                temporary.symlink_to(link)
            else:
                shutil.copyfile(entry, temporary)
                temporary.chmod(stat.S_IMODE(source_mode))
            if stat.S_ISDIR(target_mode):
                _remove(target)
            os.replace(temporary, target)
        finally:
            if temporary.exists() or temporary.is_symlink():
                temporary.unlink()
    for entry in destination.iterdir():
        if entry.name not in names:
            _remove(entry)


def synchronize(source, destination):
    source = Path(source).resolve(strict=True)
    if not source.is_dir():
        raise ValueError("Native source must be a directory")
    destination = Path(destination).absolute()
    if destination.is_symlink():
        raise ValueError("Native source cache must not be a symlink")
    destination = (destination.parent.resolve(strict=True) / destination.name).resolve()
    if source == destination or source in destination.parents or destination in source.parents:
        raise ValueError("Native source and cache directories must be separate")
    # Each comparison must read current bytes, including when called repeatedly.
    filecmp.clear_cache()
    _sync_directory(source, destination)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    synchronize(args.source, args.destination)


if __name__ == "__main__":
    main()
