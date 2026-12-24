#!/usr/bin/env python3
"""Identify the settings and programs that a build on this host would really use.

Gihon runs this as a tool probe, so its output is part of the identity of a product. A fixed probe such as `cc -v`
misses a compiler that CC selects, and a list of variables misses a new compiler at the same path.
Each argument is one part. A product names only the parts that can change it. The output holds names and digests,
never values. Missing required programs, failed version probes and missing target libraries stop the build early.
Optional host tools keep a missing identity. A later command cannot reuse settings whose content has no identity,
for example a library in RUSTFLAGS.

An isolated product runs this in its private tree, so it declares SOURCES. Both files use only the standard library.
"""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

sys.dont_write_bytecode = True
from cargo_inputs import (FLAG_VARIABLES, OPAQUE_VARIABLES, PROGRAM_VARIABLES, command_identity, command_words,
                          configuration_digest, opaque_variables, tree_digest)

SOURCES = ("scripts/build_identity.py", "scripts/cargo_inputs.py")
ROOT = Path(__file__).resolve().parents[1]

# These settings change where or how fast a command works, not its result.
NEUTRAL = frozenset({
    "CARGO_BUILD_JOBS", "CARGO_HOME", "CARGO_NET_OFFLINE", "CARGO_TARGET_DIR", "RUSTUP_HOME", "RUSTUP_AUTO_INSTALL",
    "ZIG_GLOBAL_CACHE_DIR", "ZIG_LOCAL_CACHE_DIR"})
SETTINGS = frozenset({
    "CC", "CXX", "AR", "LD", "MACOSX_DEPLOYMENT_TARGET", "SDKROOT", "SOURCE_DATE_EPOCH", "TARGET",
    "TERMINAL_ENGINE_GLIBC", "TE_BUILD_TARGET", "TE_PRIVATE_BUILD", "TIC"})
PREFIXES = ("CARGO_", "RUST", "ZIG", "PKG_CONFIG", "CC_", "CXX_", "AR_", "HOST_", "TARGET_",
            "LIBGHOSTTY_", "TE_CI_")
DARWIN = sys.platform == "darwin"
PROBE_TIMEOUT = 10
DEFAULTS = {"cc": ("cc", "-v"), "cxx": ("c++", "-v"), "ar": ("ar",) if DARWIN else ("ar", "--version"),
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
            and bool(name in SETTINGS or name.startswith(PREFIXES)
                     or FLAG_VARIABLES.fullmatch(name) or OPAQUE_VARIABLES.fullmatch(name)))


def text_digest(value):
    return hashlib.sha256(os.fsencode(value)).hexdigest()


def file_digest(path):
    with Path(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def selected(command, *version, check=True):
    """Identify a command of one or more words, such as `ccache gcc`: its programs and its version output."""
    words = command_words(command, os.environ)
    program = shutil.which(words[0]) if words else None
    if program is None:
        raise ValueError("A selected build program does not exist")
    # A wrapper has the real compiler as an argument, so identify every word that is a program.
    programs = [file_digest(path) for word in words if (path := shutil.which(word))]
    if not version:
        return {"programs": programs}
    argv = [str(Path(program).absolute()), *words[1:]] if os.name == "nt" else words
    output = subprocess.run([*argv, *version], stdin=subprocess.DEVNULL, capture_output=True, timeout=PROBE_TIMEOUT)
    if check and output.returncode:
        raise ValueError(f"Build program failed its version probe: {words[0]} (status {output.returncode})")
    return {"programs": programs, "status": output.returncode,
            "output": hashlib.sha256(output.stdout + b"\0" + output.stderr).hexdigest()}


def overrides(part):
    """Return the variables that select a program of this kind, with their commands."""
    return {name: value for name, value in sorted(os.environ.items()) if value and PROGRAM_VARIABLES[part].fullmatch(name)}


def programs(part):
    """Identify the default program and every selected one. A target or a build script can use any of them."""
    default, *version = DEFAULTS[part]
    # Overrides can select wrappers, runners or MSVC tools that do not accept the default version flags.
    # Preserve their diagnostic identity; the native SDK probe validates platform-specific tool contracts.
    chosen = {name: selected(value, *version, check=part in ("zig", "tic"))
              for name, value in overrides(part).items()}
    # ZIG and TIC replace the only use of their default. A compiler override can apply to only one target.
    if part not in ("zig", "tic") or not chosen:
        # Without tic, a build embeds no terminal description. Windows builds use the compiler of Visual Studio.
        # A later installation of such a program changes this identity.
        optional = (part == "tic" or os.name == "nt") and not shutil.which(default)
        chosen["default"] = "missing" if optional else selected(default, *version)
    return chosen


def rust(toolchain):
    """Identify the compiler behind a rustup proxy, which has the same bytes for every toolchain."""
    environment = {**os.environ, "RUSTUP_AUTO_INSTALL": "0", **({"RUSTUP_TOOLCHAIN": toolchain} if toolchain else {})}

    def output(*command):
        return subprocess.run(command, env=environment, stdin=subprocess.DEVNULL, check=True, text=True,
                              capture_output=True, timeout=PROBE_TIMEOUT).stdout.strip()

    # Cargo starts this value as one path and never splits it.
    compiler = environment.get("RUSTC") or environment.get("CARGO_BUILD_RUSTC") or "rustc"
    binaries = Path(output(compiler, "--print", "sysroot"), "bin")
    suffix = ".exe" if os.name == "nt" else ""
    return {"rustc": output(compiler, "-vV"), "cargo": output("cargo", "-vV"),
            "programs": {name: file_digest(path) for name in ("rustc", "cargo")
                         if (path := binaries / (name + suffix)).is_file()},
            "selected": {name: selected(value) for name, value in overrides("rust").items()}}


def standard_library(target):
    """Require the selected compiler's target libraries before any producer starts."""
    compiler = os.environ.get("RUSTC") or os.environ.get("CARGO_BUILD_RUSTC") or "rustc"
    directory = Path(subprocess.check_output([compiler, "--print", "target-libdir", "--target", target],
                                             stdin=subprocess.DEVNULL, text=True, timeout=PROBE_TIMEOUT,
                                             env={**os.environ, "RUSTUP_AUTO_INSTALL": "0"}).strip())
    libraries = sorted(path.name for path in directory.iterdir()) if directory.is_dir() else []
    if not any(name.startswith("libstd-") and name.endswith(".rlib") for name in libraries):
        raise ValueError(f"The selected Rust compiler has no standard library for {target}; prepare that target first")
    return libraries


def settings():
    return {name: text_digest(value) for name, value in sorted(os.environ.items()) if relevant(name)}


def cargo_configuration():
    """Identify the Cargo configuration outside the tracked files and the programs that Cargo configuration selects."""
    # Cargo reads the parents of the directory where a producer runs: this tree, or the private trees of a store.
    trees = os.environ.get("TE_GIHON_TREES")
    return [configuration_digest(os.environ, ROOT, directory) for directory in (ROOT, *([trees] if trees else ()))]


def native_sources():
    """Identify native sources that replace the pinned ones. The build checks the pinned archive itself."""
    checkout = Path(os.environ.get("TE_NATIVE_CHECKOUT") or ROOT)
    default = Path(os.environ.get("TE_NATIVE_SOURCE_DIR") or checkout / "target/sources") / "deps"
    source = os.environ.get("GHOSTTY_SOURCE_DIR")
    packages = os.environ.get("GHOSTTY_ZIG_SYSTEM_DIR") or (default if default.is_dir() else None)
    return {"source": tree_digest(source) if source else "pinned",
            "packages": tree_digest(packages) if packages else "pinned"}


def terminal():
    programs = {}
    for name in TERMINAL_PROGRAMS:
        path = shutil.which(name)
        if path is None:
            raise ValueError(f"Missing required terminal test program: {name}")
        programs[name] = file_digest(path)
    return {"programs": programs,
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
        identity = {part: identify(part) for part in sys.argv[1:]}
        # Such a variable can name content that no part covers, so the result belongs to this command only.
        if opaque_variables(os.environ):
            identity["command"] = command_identity(os.environ)
        print(json.dumps(identity, sort_keys=True))
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        sys.exit(f"Cannot identify the build: {error}")


if __name__ == "__main__":
    main()
