"""Helpers that the browser and native package producers share."""

import hashlib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def checksums(directory):
    entries = []
    for path in sorted(directory.rglob("*")):
        if path.is_file() and path != directory / "SHA256SUMS":
            with path.open("rb") as stream:
                digest = hashlib.file_digest(stream, "sha256").hexdigest()
            entries.append(f"{digest}  {path.relative_to(directory).as_posix()}\n")
    (directory / "SHA256SUMS").write_text("".join(entries))
