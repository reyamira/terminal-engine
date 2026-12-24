#!/usr/bin/env python3
"""Identify the settings and programs that a build on this host would really use.

Gihon runs this as a tool probe, so its output is part of the identity of a product. A fixed probe such as `cc -v`
misses a compiler that CC selects, and a list of variables misses a new compiler at the same path.
Each argument is one part. A product names only the parts that can change it. The output holds names and digests,
never values. A selected program that does not exist fails the probe.

An isolated product runs this in its private tree, so it declares SOURCES. This file uses only the standard library.
"""

import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys

sys.dont_write_bytecode = True
SOURCES = ("scripts/build_identity.py", "scripts/cargo_inputs.py")
ROOT = Path(__file__).resolve().parents[1]

# These settings change where or how fast a command works, not its result.
NEUTRAL = frozenset({
    "CARGO_BUILD_JOBS", "CARGO_HOME", "CARGO_NET_OFFLINE", "CARGO_TARGET_DIR", "RUSTUP_HOME", "RUSTUP_AUTO_INSTALL",
    "ZIG_GLOBAL_CACHE_DIR", "ZIG_LOCAL_CACHE_DIR"})
SETTINGS = frozenset({
    "CC", "CXX", "AR", "LD", "CFLAGS", "CXXFLAGS", "CPPFLAGS", "LDFLAGS", "LD_LIBRARY_PATH", "LD_PRELOAD",
    "MACOSX_DEPLOYMENT_TARGET", "NODE_OPTIONS", "NODE_PATH", "SDKROOT", "SOURCE_DATE_EPOCH", "TARGET",
    "TERMINAL_ENGINE_GLIBC", "TE_BUILD_TARGET", "TE_NATIVE_CFLAGS", "TE_PRIVATE_BUILD", "TIC"})
PREFIXES = ("CARGO_", "RUST", "ZIG", "PKG_CONFIG", "CC_", "CXX_", "AR_", "CFLAGS_", "CXXFLAGS_", "HOST_", "TARGET_",
            "LIBGHOSTTY_", "TE_CI_")
# The build scripts of Cargo packages read these forms: CC, HOST_CC, TARGET_CC and CC_x86_64-unknown-linux-gnu.
# The other names are options of the `cc` package, not programs.
OVERRIDES = {
    **{part: re.compile(rf"(HOST_|TARGET_)?{name}|{name}_(?!ENABLE_|FORCE_|KNOWN_|SHELL_).+") for part, name in
       (("cc", "CC"), ("cxx", "CXX"), ("ar", "AR"))},
    "ld": re.compile(r"LD|RUSTC_LINKER|CARGO_TARGET_.+_LINKER"),
    "rust": re.compile(r"RUSTC|RUSTDOC|RUSTC_(WORKSPACE_)?WRAPPER|CARGO_BUILD_(RUSTC|RUSTDOC|RUSTC_(WORKSPACE_)?WRAPPER)"),
    "zig": re.compile("ZIG"), "tic": re.compile("TIC"),
}
DARWIN = sys.platform == "darwin"
DEFAULTS = {"cc": ("cc", "-v"), "cxx": ("c++", "-v"), "ar": ("ar", "-V" if DARWIN else "--version"),
            "ld": ("ld", "-v"), "zig": ("zig", "version"), "tic": ("tic", "-V")}
# The terminal tests start these programs in a PTY.
TERMINAL_PROGRAMS = ("/bin/sh", "/bin/bash", "/bin/cat", "/bin/true", "/usr/bin/printf",
                     "env", "head", "python3", "seq", "sleep", "stty", "yes")
TERMINAL_SETTINGS = ("LANG", "LC_ALL", "LC_CTYPE", "SHELL", "TERM", "TERMINFO", "TERMINFO_DIRS")


def probe(*parts):
    """Return the tool command for these parts. It is the same on every host."""
    return ("python3", "-B", SOURCES[0], *parts)


def relevant(name):
    """Whether this environment variable can change the result of a build."""
    return (name not in NEUTRAL and not name.startswith("CARGO_TERM_")
            and (name in SETTINGS or name.startswith(PREFIXES)))


def text_digest(value):
    return hashlib.sha256(os.fsencode(value)).hexdigest()


def file_digest(path):
    with Path(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def tree(path):
    """Return one digest of the names, links and contents below a directory. Do not follow links."""
    root, result = Path(path), hashlib.sha256()
    if not root.is_dir():
        raise ValueError("A build input must name an existing directory")
    for entry in sorted(root.rglob("*")):
        if entry.is_symlink():
            content = "link:" + text_digest(os.readlink(entry))
        elif entry.is_file():
            content = file_digest(entry)
        else:
            continue
        result.update(json.dumps([entry.relative_to(root).as_posix(), content]).encode())
    return result.hexdigest()


def selected(command, *version):
    """Identify a command of one or more words, such as `ccache gcc`: its programs and its version output."""
    words = shlex.split(command, posix=os.name != "nt")
    if not words or not shutil.which(words[0]):
        raise ValueError("A selected build program does not exist")
    # A wrapper has the real compiler as an argument, so identify every word that is a program.
    programs = [file_digest(path) for word in words if (path := shutil.which(word))]
    if not version:
        return {"programs": programs}
    output = subprocess.run([*words, *version], stdin=subprocess.DEVNULL, capture_output=True)
    return {"programs": programs, "status": output.returncode,
            "output": hashlib.sha256(output.stdout + b"\0" + output.stderr).hexdigest()}


def overrides(part):
    """Return the variables that select a program of this kind, with their commands."""
    return {name: value for name, value in sorted(os.environ.items()) if value and OVERRIDES[part].fullmatch(name)}


def programs(part):
    """Identify the default program and every selected one. A target or a build script can use any of them."""
    default, *version = DEFAULTS[part]
    chosen = {name: selected(value, *version) for name, value in overrides(part).items()}
    # ZIG and TIC replace the only use of their default. A compiler override can apply to only one target.
    if part not in ("zig", "tic") or not chosen:
        # Without tic, a build embeds no terminal description. Windows builds use the compiler of Visual Studio.
        # A later installation of such a program changes this identity.
        optional = (part == "tic" or os.name == "nt") and not shutil.which(default)
        chosen["default"] = "missing" if optional else selected(default, *version)
    return chosen


def rust(toolchain):
    """Identify the compiler behind a rustup proxy, which has the same bytes for every toolchain."""
    environment = {**os.environ, **({"RUSTUP_TOOLCHAIN": toolchain} if toolchain else {})}

    def output(*command):
        return subprocess.run(command, env=environment, stdin=subprocess.DEVNULL, check=True, text=True,
                              capture_output=True).stdout.strip()

    compiler = shlex.split(environment.get("RUSTC") or environment.get("CARGO_BUILD_RUSTC") or "rustc",
                           posix=os.name != "nt")
    binaries = Path(output(*compiler, "--print", "sysroot"), "bin")
    suffix = ".exe" if os.name == "nt" else ""
    return {"rustc": output(*compiler, "-vV"), "cargo": output("cargo", "-vV"),
            "programs": {name: file_digest(path) for name in ("rustc", "cargo")
                         if (path := binaries / (name + suffix)).is_file()},
            "selected": {name: selected(value) for name, value in overrides("rust").items()}}


def standard_library(target):
    """The file names contain the hash of the compiler and its crates."""
    directory = Path(subprocess.check_output(["rustc", "--print", "target-libdir", "--target", target],
                                             stdin=subprocess.DEVNULL, text=True).strip())
    return sorted(path.name for path in directory.iterdir()) if directory.is_dir() else "missing"


def settings():
    return {name: text_digest(value) for name, value in sorted(os.environ.items()) if relevant(name)}


def cargo_configuration():
    """Identify the Cargo configuration that applies outside the tracked files."""
    from cargo_inputs import configuration_digest
    # Cargo reads the parents of the directory where a producer runs: this tree, or the private trees of a store.
    trees = os.environ.get("TE_GIHON_TREES")
    return [configuration_digest(os.environ, ROOT, directory) for directory in (ROOT, *([trees] if trees else ()))]


def native_sources():
    """Identify native sources that replace the pinned ones. The build checks the pinned archive itself."""
    checkout = Path(os.environ.get("TE_NATIVE_CHECKOUT") or ROOT)
    default = Path(os.environ.get("TE_NATIVE_SOURCE_DIR") or checkout / "target/sources") / "deps"
    source = os.environ.get("GHOSTTY_SOURCE_DIR")
    packages = os.environ.get("GHOSTTY_ZIG_SYSTEM_DIR") or (default if default.is_dir() else None)
    return {"source": tree(source) if source else "pinned", "packages": tree(packages) if packages else "pinned"}


def terminal():
    return {"programs": {name: file_digest(path) if (path := shutil.which(name)) else "missing"
                         for name in TERMINAL_PROGRAMS},
            "settings": {name: text_digest(os.environ[name]) for name in TERMINAL_SETTINGS if name in os.environ}}


def identify(part):
    name, _, value = part.partition("=")
    if name in DEFAULTS and not value:
        return programs(name)
    if name == "rust":
        return rust(value)
    if name == "std" and value:
        return standard_library(value)
    parts = {"settings": settings, "cargo": cargo_configuration, "native-sources": native_sources, "terminal": terminal}
    if name not in parts or value:
        raise ValueError(f"Unknown part of a build identity: {part}")
    return parts[name]()


def main():
    try:
        print(json.dumps({part: identify(part) for part in sys.argv[1:]}, sort_keys=True))
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"Cannot identify the build: {error}")


if __name__ == "__main__":
    main()
