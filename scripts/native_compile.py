#!/usr/bin/env python3
"""Compile everything of the native SDK graph that needs Rust. Gihon starts this program in the product's private tree.

This is a separate program, so a change to a later stage in native_stages.py compiles nothing again.
That module uses the helpers here, never the other way around.
"""

import argparse
import json
import os
from pathlib import Path
import resource
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import native_package
from package_files import ROOT

LIBRARY = "libterminal_engine_interop.so.1"
C, SCRIPTS = ROOT / "crates/c", ROOT / "scripts"


def run(*command, **options):
    subprocess.run(list(map(str, command)), check=True, stdin=subprocess.DEVNULL, **options)


def python(script, *arguments, **options):
    run(sys.executable, "-I", "-B", script, *arguments, **options)


def product():
    """Return the output path of this product: a new file, or an existing directory for several files."""
    return Path(os.environ["GIHON_OUTPUT"])


def pack(directory, archive):
    """Keep a tree with its links and executable bits in one file, without this host's owners or times."""
    def normalize(info):
        info.uid = info.gid = info.mtime = 0
        info.uname = info.gname = ""
        return info

    with tarfile.open(archive, "w", format=tarfile.PAX_FORMAT) as tar:
        for path in sorted(directory.rglob("*")):
            tar.add(path, path.relative_to(directory), recursive=False, filter=normalize)


def usage(name, started):
    """Report the cost of this producer. CPU includes finished children. RSS is a process maximum, not a sum."""
    used = resource.getrusage(resource.RUSAGE_CHILDREN)
    wall = os.times().elapsed - started
    return (f"PROFILE phase={name} wall_s={wall:.1f} user_s={used.ru_utime:.1f} sys_s={used.ru_stime:.1f} "
            f"max_rss_kb={used.ru_maxrss}")


def unwind_on_signals():
    """Turn termination signals into a normal exit, so that temporary files are removed."""
    def stop(number, _frame):
        raise SystemExit(128 + number)

    for number in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
        signal.signal(number, stop)


def test_program(cargo, options):
    """Compile the unit tests of the C library and return their program."""
    command = [*map(str, cargo), "test", "--lib", "--no-run", *map(str, options),
               "--message-format=json-render-diagnostics"]
    events = map(json.loads, subprocess.check_output(command, stdin=subprocess.DEVNULL, text=True).splitlines())
    programs = {event["executable"] for event in events if event["reason"] == "compiler-artifact"
                and event["target"]["name"] == "terminal_engine_interop" and event.get("executable")}
    if len(programs) != 1:
        raise ValueError("Expected one test program of the C library")
    return Path(programs.pop())


def compile_native(output, work):
    """Publish the canonical library, complete schema and commit-free build record before any later checks."""
    library, schema = output / LIBRARY, output / "schema.json"
    build = ("bash", C / "build-library.sh", "release", "directory")
    run(*build, library)
    python(C / "schema.py", "dump", library, schema, "--features", "directory")
    contract = json.loads((C / "schema.json").read_text())
    methods = {(method["owner"], method["name"]) for method in contract["methods"]}
    # ABI 1.2 started with these counts. Later additions can only increase them.
    if len(methods) != len(contract["methods"]) or len(methods) < 148 or len(contract["types"]) < 107:
        raise ValueError("Incomplete or duplicate SDK declarations")
    if json.loads(schema.read_text()) != contract:
        raise ValueError("The compiled SDK does not have the full contract")
    # This tree has no Git data, so the record names no commit. scripts/native_provenance.py adds it to the packages.
    native_package.prepare(library, work / "record")
    pack(work / "record", output / "record.tar")


def compile_compatibility(output, _work):
    """Build a later compatible SDK without blocking packages of the canonical library."""
    schema = Path(os.environ["GIHON_DEP_compiled"]) / "schema.json"
    later, later_schema = output / "next.so.1", output / "next-schema.json"
    run("bash", C / "build-library.sh", "release", "directory", later,
        env={**os.environ, "TE_SDK_COMPAT_BUILD": "1"})
    shutil.copyfile(schema, later_schema)
    python(C / "contract/next-sdk.py", later_schema)
    python(C / "schema.py", "check", later, later_schema, "--baseline", schema)


def compile_fixtures(output, _work):
    """Compile remote and device fixtures and the decoder properties independently of package production."""
    cargo = ("bash", SCRIPTS / "native-build-env.sh", "--cargo", ROOT, "cargo")
    options = ("--offline", "--locked", "--release", "--manifest-path", C / "Cargo.toml", "--features", "directory")
    run(*cargo, "build", *options, "-p", "terminal-engine-c", "-p", "terminal-engine-bindings",
        "-p", "terminal-engine-remote", "--example", "remote_python", "--bin", "terminal-engine-device")
    release = Path(os.environ["CARGO_TARGET_DIR"], "release")
    programs = {"remote_python": release / "examples/remote_python",
                "terminal-engine-device": release / "terminal-engine-device",
                "decoder-properties": test_program(cargo, options)}
    for name, program in programs.items():
        shutil.copyfile(program, output / name)
        run("strip", "--strip-debug", output / name)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("stage", choices=("compiled", "compatibility", "fixtures"), nargs="?", default="compiled")
    args = parser.parse_args()
    action = {"compiled": compile_native, "compatibility": compile_compatibility, "fixtures": compile_fixtures}[args.stage]
    os.umask(0o022)
    unwind_on_signals()
    os.environ["LC_ALL"] = "C"
    started = os.times().elapsed
    try:
        # Compiler flags contain TMPDIR, so keep the stable directory of the caller.
        with tempfile.TemporaryDirectory(prefix="terminal-engine-") as temporary:
            action(product(), Path(temporary))
    except (OSError, ValueError, KeyError, tarfile.TarError, subprocess.CalledProcessError) as error:
        sys.exit(f"Native compilation failed: {error}")
    print(usage(args.stage, started), file=sys.stderr)


if __name__ == "__main__":
    main()
