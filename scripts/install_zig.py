#!/usr/bin/env python3
"""Print the path of the pinned Zig compiler. Install it only if this machine has no compatible one.

The first available source wins:

1. The program that ZIG or PATH selects, if it has the pinned version.
2. An earlier installation by this script.
3. A saved archive: a restored cache in CI, or target/zig/downloads.
4. A mirror, and then ziglang.org. A stalled source costs seconds, not minutes.

The checksums below decide which archives are valid, so no mirror or cache needs trust. This script never runs a
compiler from a cache: a cache holds only the archive.

--static accepts only a static Linux program with its library beside it. Alpine containers mount that directory.
--identity prints the identity of the program that this script would select. It installs nothing.
"""

import argparse
import hashlib
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
PINS = "crates/native/libghostty-vt-sys/native/inputs.rs"
VERSION = re.search(r'^pub const ZIG_VERSION: &str = "([^"]+)";', (ROOT / PINS).read_text(), re.MULTILINE)[1]
# From https://ziglang.org/download/index.json. Change them together with ZIG_VERSION and local-native.Dockerfile.
CHECKSUMS = {
    "zig-x86_64-linux-0.17.1.tar.xz": "3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a",
    "zig-aarch64-linux-0.17.1.tar.xz": "a1546d5646eb184437918d6635ca6b762a0e889eac09cef720ee7a1ed3fe7795",
    "zig-x86_64-macos-0.17.1.tar.xz": "9af07b20319fbd0c92ee46ad23e81d6a782b1aaea2cfb8dcbff35f1d2c7ddbb7",
    "zig-aarch64-macos-0.17.1.tar.xz": "75f1bc7a1e9852f17ec9a0c1895f767c4ec56d46bc8a834920eece1d0359dd8d",
    "zig-x86_64-windows-0.17.1.zip": "b03f477a1943673e02aca0f570e8030dffd536ce1f45cbc4d3326ec31159562e",
}
# Zig asks automatic users to prefer mirrors: https://ziglang.org/download/community-mirrors/
SOURCES = ("https://pkg.hexops.org/zig", "https://pkg.earth/zig", "https://pkg.alexrp.com/zig",
           "https://zig.linus.dev/zig", f"https://ziglang.org/download/{VERSION}")
SOURCE_SECONDS = 150
TOTAL_SECONDS = 300

_ARCHITECTURE = {"amd64": "x86_64", "arm64": "aarch64"}.get(platform.machine().lower(), platform.machine().lower())
_SYSTEM = {"Darwin": "macos"}.get(platform.system(), platform.system().lower())
NAME = f"zig-{_ARCHITECTURE}-{_SYSTEM}-{VERSION}"
ARCHIVE = NAME + (".zip" if _SYSTEM == "windows" else ".tar.xz")
PROGRAM = "zig.exe" if _SYSTEM == "windows" else "zig"
HOSTED = os.environ.get("GITHUB_ACTIONS") == "true"


def _state():
    """Producers run in a private tree. Their downloads belong to the checkout."""
    return Path(os.environ.get("TE_NATIVE_CHECKOUT") or ROOT) / "target/zig"


def archive_path():
    return (Path(os.environ["RUNNER_TEMP"]) if HOSTED else _state() / "downloads") / ARCHIVE


def directory():
    """Return the installation directory. Zig reuses its build cache only while its own path stays the same."""
    if not HOSTED:
        return _state() / NAME
    # The tool cache of GitHub's Windows runners is on a slow drive. Their temporary directory has a stable path too.
    slow = _SYSTEM == "windows" and os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted"
    tools = Path(os.environ["RUNNER_TEMP" if slow else "RUNNER_TOOL_CACHE"])
    return tools / "zig" / VERSION / {"x86_64": "x64", "aarch64": "arm64"}[_ARCHITECTURE]


def _digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def _is_pinned(program):
    try:
        output = subprocess.run([program, "version"], stdin=subprocess.DEVNULL, capture_output=True, text=True,
                                check=True, timeout=60).stdout
    except (OSError, subprocess.SubprocessError):
        return False
    return output.strip() == VERSION


def _is_static(program):
    """Whether this 64-bit ELF program needs no dynamic loader and has its library beside it."""
    with program.open("rb") as stream:
        header = stream.read(64)
        if header[:5] != b"\x7fELF\x02":
            return False
        size, count = (int.from_bytes(header[offset:offset + 2], "little") for offset in (54, 56))
        stream.seek(int.from_bytes(header[32:40], "little"))
        segments = stream.read(size * count)
    interpreter = 3  # PT_INTERP
    return (all(int.from_bytes(segments[start:start + 4], "little") != interpreter
                for start in range(0, len(segments), size))
            and (program.parent / "lib/std").is_dir())


def selected(static=False):
    """Return the compatible program that ZIG or PATH selects."""
    found = shutil.which(os.environ.get("ZIG") or "zig")
    if not found:
        return None
    # Keep a link: some version managers select their tool by the name of the link.
    program = Path(found).resolve() if static else Path(found).absolute()
    return program if (not static or _is_static(program)) and _is_pinned(program) else None


def installed():
    program = directory() / PROGRAM
    return program if _is_pinned(program) else None


def find(static=False):
    """Return a compatible program that needs no installation."""
    return selected(static) or installed()


def identity(static=False):
    """An installation comes from the pinned archive, so its identity is the same before and after it."""
    program = selected(static)
    return f"program {_digest(program)}" if program else f"archive {_checksum()}"


def _checksum():
    if ARCHIVE not in CHECKSUMS:
        raise ValueError(f"scripts/install_zig.py has no pinned checksum for {ARCHIVE}")
    return CHECKSUMS[ARCHIVE]


def _download(destination):
    deadline = time.monotonic() + TOTAL_SECONDS
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".zig-", dir=destination.parent) as temporary:
        partial = Path(temporary, ARCHIVE)
        for source in SOURCES:
            remaining = int(deadline - time.monotonic())
            if remaining <= 0:
                break
            print(f"Downloading {ARCHIVE} from {source}", file=sys.stderr)
            # Leave a source that sends less than 256 KiB/s for 15 seconds.
            status = subprocess.run(
                ["curl", "--fail", "--silent", "--show-error", "--location", "--proto", "=https",
                 "--connect-timeout", "10", "--speed-limit", "262144", "--speed-time", "15",
                 "--max-time", str(min(SOURCE_SECONDS, remaining)), "--output", str(partial),
                 f"{source}/{ARCHIVE}?source=terminal-engine"], stdin=subprocess.DEVNULL, stdout=sys.stderr).returncode
            if status == 0 and _digest(partial) == _checksum():
                partial.replace(destination)
                return
            print(f"{source} failed: " + (f"curl status {status}" if status else "wrong checksum"), file=sys.stderr)
    raise ValueError(f"No source supplied {ARCHIVE}. Install Zig {VERSION}, or save its official archive as {destination}")


def _archive():
    path = archive_path()
    if not path.is_file() or _digest(path) != _checksum():
        _download(path)
    return path


def install(static=False):
    """Return a compatible program. Extract the verified archive if there is none."""
    if program := find(static):
        return program
    _checksum()  # Refuse an unsupported host before any download.
    archive, destination = _archive(), directory()
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".zig-", dir=destination.parent) as temporary:
        # Zip extraction accepts no filter. It already keeps every file inside the directory.
        shutil.unpack_archive(archive, temporary, **({} if archive.suffix == ".zip" else {"filter": "data"}))
        # Another process can finish the same installation first. Replace only a damaged one.
        if not installed():
            shutil.rmtree(destination, ignore_errors=True)
            Path(temporary, NAME).rename(destination)
    if not (program := installed()):
        raise ValueError(f"The installed Zig program does not report version {VERSION}: {destination}")
    return program


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--static", action="store_true", help="require a program that also runs in Alpine")
    parser.add_argument("--identity", action="store_true", help="print the identity of the program and install nothing")
    args = parser.parse_args()
    try:
        print(identity(args.static) if args.identity else install(args.static))
    except (OSError, ValueError, shutil.ReadError) as error:
        parser.exit(1, f"Cannot select Zig {VERSION}: {error}\n")


if __name__ == "__main__":
    main()
