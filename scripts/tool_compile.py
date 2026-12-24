#!/usr/bin/env python3
"""Compile host tools once; leave public metadata and archive creation to the packaging product."""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess

BINARIES = tuple("terminal-engine-" + suffix for suffix in ("operations", "remote", "device", "supervisor"))


def capture(*command):
    return subprocess.check_output(command, text=True)


def main():
    # Gihon outputs are regular files, so the binaries stay flat beside the platform report.
    output = Path(os.environ["GIHON_OUTPUT"])
    host = next(line[6:] for line in capture(os.environ.get("RUSTC", "rustc"), "-vV").splitlines()
                if line.startswith("host: "))
    if not host.endswith("-linux-gnu") or os.environ.get("CARGO_BUILD_TARGET", host) != host:
        raise ValueError("Host tools require the native GNU/Linux target")
    baseline = os.environ.get("TERMINAL_ENGINE_GLIBC", "")
    if baseline and not re.fullmatch(r"2\.[0-9]+", baseline):
        raise ValueError("Expected glibc 2.MINOR")
    build = ["cargo", "zigbuild", "--target", f"{host}.{baseline}"] if baseline else ["cargo", "build"]
    command = ["bash", "scripts/native-build-env.sh", "--cargo", str(Path.cwd()), *build, "--release", "--locked",
               "--bins", "-p", "terminal-engine-operations", "-p", "terminal-engine-remote", "--features",
               "terminal-engine-operations/remote,terminal-engine-remote/directory,terminal-engine-remote/relay-server,"
               "terminal-engine-remote/blobs,terminal-engine-remote/delivery-store",
               "--message-format=json-render-diagnostics"]
    output.mkdir(parents=True, exist_ok=True)
    expected = set(BINARIES)
    with subprocess.Popen(command, stdout=subprocess.PIPE, text=True) as process:
        for line in process.stdout:
            event = json.loads(line)
            name = event.get("target", {}).get("name")
            if event.get("reason") == "compiler-artifact" and event.get("executable") and name in expected:
                shutil.copy2(event["executable"], output / name)
                expected.remove(name)
    if process.returncode:
        raise ValueError("Host tools compilation failed")
    if expected:
        raise ValueError(f"Missing host tools: {sorted(expected)}")
    # Record requirements from the linked executables, not from the build system.
    report = [f"Target: {host}", capture(os.environ.get("RUSTC", "rustc"), "--version").strip()]
    for name in BINARIES:
        binary = str(output / name)
        header, dynamic, versions = (capture("readelf", flag, binary) for flag in ("-hW", "-dW", "-VW"))
        if re.search(r"\((?:RPATH|RUNPATH)\)", dynamic):
            raise ValueError(f"Unexpected runtime search path in {name}")
        required = max((tuple(map(int, value.split("."))) for value in re.findall(r"GLIBC_([0-9]+(?:\.[0-9]+)+)", versions)),
                       default=())
        if baseline and required > tuple(map(int, baseline.split("."))):
            raise ValueError(f"{name} requires a newer glibc than {baseline}")
        report += ["", name, *(line for line in header.splitlines() if "Class:" in line or "Machine:" in line),
                   *(line for line in dynamic.splitlines() if "NEEDED" in line),
                   "GLIBC_" + ".".join(map(str, required))]
    (output / "PLATFORM.txt").write_text("\n".join(report) + "\n")


if __name__ == "__main__":
    main()
