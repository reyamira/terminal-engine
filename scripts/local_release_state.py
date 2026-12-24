"""Private, crash-durable state for local release handoff and baseline retention."""

import json
import os
from pathlib import Path
import tempfile


def private_directory(path):
    path = Path(path).absolute()
    if path.is_symlink() or path.resolve() != path:
        raise ValueError(f"Private release state must not use symlinks: {path}")
    missing = []
    ancestor = path
    while not ancestor.exists():
        missing.append(ancestor)
        ancestor = ancestor.parent
    path.mkdir(parents=True, exist_ok=True, mode=0o700)
    for created in reversed(missing):
        created.chmod(0o700)
        sync_directory(created)
        sync_directory(created.parent)
    if path.stat().st_mode & 0o777 != 0o700:
        path.chmod(0o700)
        sync_directory(path)
    return path


def sync_directory(path):
    descriptor = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def save_bytes(path, data):
    """Atomically replace a private file and persist its directory entry."""
    path = Path(path)
    directory = private_directory(path.parent)
    if path.is_symlink():
        raise ValueError(f"Release state must not use symlinks: {path}")
    with tempfile.NamedTemporaryFile(mode="wb", dir=directory, delete=False) as stream:
        temporary = Path(stream.name)
        try:
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
            os.replace(temporary, path)
            sync_directory(directory)
            sync_directory(directory.parent)
        finally:
            temporary.unlink(missing_ok=True)


def save(path, value):
    """Commit a private JSON record before its related remote side effect starts."""
    save_bytes(path, (json.dumps(value, indent=2, sort_keys=True) + "\n").encode())
