#!/usr/bin/env python3
"""Build or check the static VT installation shared by Ubuntu 24.04 x86_64 CI jobs."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
SYS = ROOT / "crates/native/libghostty-vt-sys"
PREFIX = ROOT / "target/ci-vt"
TARGET = "x86_64-unknown-linux-gnu"
FEATURES = "kitty-graphics,osc-context"
ARCHIVE = Path("lib/libghostty-vt.a")
MANIFEST = PREFIX / "manifest.json"


def digest(path):
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"Expected a regular VT file: {path}")
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def files(directory):
    for path in directory.rglob("*"):
        if path.is_symlink() or not path.is_dir():
            yield path


def key():
    # native/ includes the compiler and archive pins, adapters and all Zig patches.
    # Rust application dependencies and checkout timestamps do not affect this archive.
    paths = [Path(__file__).resolve(), SYS / "Cargo.toml", SYS / "build.rs", *files(SYS / "native")]
    inputs = {str(path.relative_to(ROOT)): digest(path) for path in paths}
    return "te-vt-ubuntu24.04-x64-v1-" + hashlib.sha256(json.dumps(inputs, sort_keys=True).encode()).hexdigest()


def manifest(identity):
    if PREFIX.resolve() != PREFIX:
        raise ValueError("Unexpected VT installation path")
    inventory = {}
    for path in files(PREFIX):
        if path == MANIFEST:
            continue
        name = path.relative_to(PREFIX)
        if name != ARCHIVE and not (name.parts[0] == "include" and name.suffix == ".h"):
            raise ValueError(f"Unexpected VT file: {name}")
        inventory[str(name)] = digest(path)
    if "include/ghostty/vt.h" not in inventory or str(ARCHIVE) not in inventory:
        raise ValueError("Missing VT archive or public header")
    return {"key": identity, "files": inventory}


def build(identity):
    if "TE_CI_VT" in os.environ or os.environ.get("LIBGHOSTTY_VT_SYS_OPTIMIZE") != "ReleaseFast":
        raise ValueError("Build VT from source with LIBGHOSTTY_VT_SYS_OPTIMIZE=ReleaseFast")
    if f"host: {TARGET}" not in subprocess.check_output(["rustc", "-vV"], text=True).splitlines():
        raise ValueError(f"Expected a native {TARGET} build")
    # Never infer the install directory from old Cargo output or a wildcard.
    package = subprocess.check_output(["cargo", "pkgid", "--locked", "--manifest-path", SYS / "Cargo.toml"],
                                      cwd=ROOT, text=True).strip()
    PREFIX.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(dir=PREFIX.parent) as target:
        output = subprocess.check_output([
            "cargo", "build", "--locked", "--release", "-p", "terminal-engine-vt-sys",
            "--features", FEATURES, "--target", TARGET, "--target-dir", target,
            "--message-format=json-render-diagnostics",
        ], cwd=ROOT, text=True)
        out, = (Path(message["out_dir"]) for message in map(json.loads, output.splitlines())
                if message["reason"] == "build-script-executed" and message["package_id"] == package)
        install = out / "ghostty-install"
        (PREFIX / "lib").mkdir()
        shutil.copyfile(install / ARCHIVE, PREFIX / ARCHIVE)
        shutil.copytree(install / "include", PREFIX / "include", symlinks=True)
    MANIFEST.write_text(json.dumps(manifest(identity), sort_keys=True) + "\n")


def main(command):
    for name in ("GHOSTTY_SOURCE_DIR", "GHOSTTY_SOURCE_ARCHIVE", "GHOSTTY_ZIG_SYSTEM_DIR",
                 "TERMINAL_ENGINE_GLIBC", "ZIG_LIB_DIR", "DOCS_RS", "CARGO_CFG_MIRI"):
        if name in os.environ:
            raise ValueError(f"CI VT does not accept {name}")
    if (os.environ.get("LIBGHOSTTY_VT_SYS_OPTIMIZE", "ReleaseFast") != "ReleaseFast"
            or os.environ.get("LIBGHOSTTY_VT_SYS_CPU", "baseline") != "baseline"):
        raise ValueError("CI VT requires ReleaseFast and the baseline CPU")
    identity = key()
    if command == "key":
        print(identity)
    elif command == "build":
        build(identity)
    elif command == "verify":
        if MANIFEST.is_symlink() or json.loads(MANIFEST.read_text()) != manifest(identity):
            raise ValueError("VT inputs, inventory or file checksums do not match this checkout")
        print(f"Verified Ghostty VT: {identity}")
    else:
        raise ValueError("usage: ci-vt.py {key|build|verify}")


if __name__ == "__main__":
    try:
        main(sys.argv[1] if len(sys.argv) == 2 else None)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"ci-vt: {error}")
