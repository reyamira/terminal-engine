#!/usr/bin/env python3
"""Build or verify the Ubuntu 24.04 x86_64 static VT installation."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib

SYS = Path(__file__).resolve().parents[1]
ROOT = SYS.parent.parent.parent
PREFIX = ROOT / "target/ci-vt"
TARGET = "x86_64-unknown-linux-gnu"
FEATURES = "kitty-graphics,osc-context"
ARCHIVE = Path("lib/libghostty-vt.a")
PACKAGE = Path("crates/native/libghostty-vt-sys")


def regular(path):
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"Expected a regular VT file: {path}")
    return path


def digest(path):
    with regular(path).open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def files(directory):
    for path in directory.rglob("*"):
        if path.is_symlink() or not path.is_dir():
            yield path


def key():
    # Cargo normalizes Cargo.toml when packaging. Its original bytes remain in
    # Cargo.toml.orig, so published crates and this checkout share one identity.
    original = SYS / "Cargo.toml.orig"
    cargo = original if original.exists() else SYS / "Cargo.toml"
    # The crate version does not reach the native build, so a version-only
    # release keeps its prebuild. Every other manifest setting stays an input.
    settings = tomllib.loads(regular(cargo).read_text(encoding="utf-8"))
    settings["package"].pop("version", None)
    inputs = {(PACKAGE / "Cargo.toml").as_posix(): hashlib.sha256(json.dumps(settings, sort_keys=True).encode()).hexdigest()}
    for path in [SYS / "build.rs", *files(SYS / "native")]:
        inputs[(PACKAGE / path.relative_to(SYS)).as_posix()] = digest(path)
    return "te-vt-ubuntu24.04-x64-v2-" + hashlib.sha256(json.dumps(inputs, sort_keys=True).encode()).hexdigest()


def manifest(identity, prefix):
    if not prefix.is_absolute() or prefix.resolve() != prefix or not prefix.is_dir():
        raise ValueError("Expected an absolute VT installation path without symlinks")
    inventory = {}
    for path in files(prefix):
        if path == prefix / "manifest.json":
            continue
        name = path.relative_to(prefix)
        if name != ARCHIVE and not (name.parts[0] == "include" and name.suffix == ".h"):
            raise ValueError(f"Unexpected VT file: {name}")
        inventory[str(name)] = digest(path)
    if "include/ghostty/vt.h" not in inventory or str(ARCHIVE) not in inventory:
        raise ValueError("Missing VT archive or public header")
    return {"key": identity, "files": inventory}


def verify(identity, prefix, trusted_manifest=None):
    path = prefix / "manifest.json"
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"Expected a regular VT manifest: {path}")
    contents = path.read_bytes()
    actual = hashlib.sha256(contents).hexdigest()
    if trusted_manifest is not None:
        if (len(trusted_manifest) != 64
                or any(char not in "0123456789abcdef" for char in trusted_manifest)):
            raise ValueError("Expected a lowercase SHA256 from the verified VT artifact")
        if actual != trusted_manifest:
            raise ValueError("VT manifest does not match the attestation-verified artifact")
    if json.loads(contents) != manifest(identity, prefix):
        raise ValueError("VT inputs, inventory or file checksums do not match this package")
    print(f"Verified Ghostty VT: {identity}")


def normalize_archive(archive):
    # Zig preserves absolute object filenames in archive tables. They are not
    # needed for linking, and the temporary producer directory must stay private.
    zig = os.environ.get("ZIG", "zig")
    members = subprocess.check_output([zig, "ar", "t", archive], text=True).splitlines()
    with tempfile.TemporaryDirectory(dir=archive.parent) as temporary:
        stage = Path(temporary)
        objects = []
        for index, member in enumerate(members):
            path = stage / f"member-{index}.o"
            with path.open("wb") as stream:
                subprocess.run([zig, "ar", "pP", archive, member], stdout=stream, check=True)
            objects.append(path)
        normalized = stage / "library.a"
        subprocess.run([zig, "ar", "rcsD", normalized, *objects], check=True)
        normalized.replace(archive)


def build(identity):
    if ("TE_CI_VT" in os.environ or "TE_CI_VT_MANIFEST_SHA256" in os.environ
            or os.environ.get("LIBGHOSTTY_VT_SYS_OPTIMIZE") != "ReleaseFast"):
        raise ValueError("Build VT from source with LIBGHOSTTY_VT_SYS_OPTIMIZE=ReleaseFast and no TE_CI_VT variables")
    if f"host: {TARGET}" not in subprocess.check_output(["rustc", "-vV"], text=True).splitlines():
        raise ValueError(f"Expected a native {TARGET} build")
    # Never infer the install directory from old Cargo output or a wildcard.
    package = subprocess.check_output(["cargo", "pkgid", "--locked", "--manifest-path", SYS / "Cargo.toml"],
                                      cwd=ROOT, text=True).strip()
    PREFIX.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(dir=PREFIX.parent) as target:
        output = subprocess.check_output([
            "bash", SYS / "native/compiler-paths.sh", "--cargo", ROOT,
            "cargo", "build", "--locked", "--release", "-p", "terminal-engine-vt-sys",
            "--features", FEATURES, "--target", TARGET, "--target-dir", target,
            "--message-format=json-render-diagnostics",
        ], cwd=ROOT, text=True, env=dict(os.environ, CARGO_TARGET_DIR=target, TE_BUILD_TARGET=TARGET))
        out, = (Path(message["out_dir"]) for message in map(json.loads, output.splitlines())
                if message["reason"] == "build-script-executed" and message["package_id"] == package)
        install = out / "ghostty-install"
        (PREFIX / "lib").mkdir()
        shutil.copyfile(install / ARCHIVE, PREFIX / ARCHIVE)
        normalize_archive(PREFIX / ARCHIVE)
        shutil.copytree(install / "include", PREFIX / "include", symlinks=True)
    (PREFIX / "manifest.json").write_text(json.dumps(manifest(identity, PREFIX), sort_keys=True) + "\n")


def main(arguments):
    for name in ("GHOSTTY_SOURCE_DIR", "GHOSTTY_SOURCE_ARCHIVE", "GHOSTTY_ZIG_SYSTEM_DIR",
                 "TERMINAL_ENGINE_GLIBC", "ZIG_LIB_DIR", "DOCS_RS", "CARGO_CFG_MIRI"):
        if name in os.environ:
            raise ValueError(f"CI VT does not accept {name}")
    if (os.environ.get("LIBGHOSTTY_VT_SYS_OPTIMIZE", "ReleaseFast") != "ReleaseFast"
            or os.environ.get("LIBGHOSTTY_VT_SYS_CPU", "baseline") != "baseline"):
        raise ValueError("CI VT requires ReleaseFast and the baseline CPU")
    identity = key()
    if arguments == ["key"]:
        print(identity)
    elif arguments == ["build"]:
        build(identity)
    elif arguments == ["verify"]:
        verify(identity, PREFIX)
    elif len(arguments) == 3 and arguments[0] == "verify":
        verify(identity, Path(arguments[1]), arguments[2])
    else:
        raise ValueError("usage: ci-vt.py {key|build|verify} or ci_vt.py verify PREFIX MANIFEST_SHA256")


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"ci-vt: {error}")
