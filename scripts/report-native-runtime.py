#!/usr/bin/env python3
"""Report native loader requirements without claiming untested OS compatibility."""

import argparse
import json
import platform
from pathlib import Path
import re
import subprocess
import sys


def command(*arguments):
    return subprocess.check_output(arguments, text=True, stderr=subprocess.STDOUT, timeout=30)


def version_key(version):
    return tuple(map(int, version.split(".")))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("library", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    library = str(args.library.resolve(strict=True))
    report = {
        "system": platform.system(),
        "machine": platform.machine(),
        "host_release": platform.release(),
        "python": platform.python_version(),
        "python_minimum": "3.11",
        "library": Path(library).name,
        "scope": "Native local C and installed Python execution on this host only.",
        "unsupported_claims": [
            "No manylinux or musllinux certification.",
            "No universal macOS wheel or older OS runtime certification.",
            "No Windows, 32-bit, musl arm64, mobile or GPU runtime validation.",
            "The seven-language gate covers Linux x86_64 glibc only.",
        ],
    }
    if sys.platform == "linux":
        symbols = command("readelf", "--dyn-syms", "--wide", library)
        versions = sorted(set(re.findall(r"@GLIBC_([0-9]+(?:\.[0-9]+)+)", symbols)), key=version_key)
        report["glibc_symbol_floor"] = versions[-1] if versions else None
        report["glibc_symbol_versions"] = versions
        report["elf_dynamic"] = command("readelf", "--dynamic", library)
        report["loader_resolution"] = command("ldd", library)
        if "not found" in report["loader_resolution"]:
            parser.error("Native library has unresolved runtime dependencies")
        libc = subprocess.run(["ldd", "--version"], text=True, capture_output=True, timeout=30)
        report["host_libc"] = libc.stdout + libc.stderr
        if libc.returncode and "musl libc" not in report["host_libc"]:
            parser.error("Cannot determine host libc version")
        report["minimum_interpretation"] = (
            "GLIBC symbol floor is necessary, not sufficient; dependency and kernel requirements also apply."
            if versions else
            "musl does not encode a version floor; only this container's libc and kernel are exercised."
        )
    elif sys.platform == "darwin":
        load_commands = command("otool", "-l", library)
        minimums = re.findall(r"\bminos\s+([0-9.]+)", load_commands)
        minimums += re.findall(r"cmd LC_VERSION_MIN_MACOSX\s+cmdsize \d+\s+version ([0-9.]+)", load_commands)
        if not minimums:
            parser.error("Native library does not declare a macOS deployment target")
        report["macho_deployment_target"] = max(minimums, key=version_key)
        report["macos_host"] = platform.mac_ver()[0]
        report["linked_libraries"] = command("otool", "-L", library)
        report["minimum_interpretation"] = "Mach-O deployment target is not proof on older macOS; the wheel promises this host OS only."
    else:
        parser.error("Runtime reporting supports Linux and macOS only")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    text = json.dumps(report, indent=2) + "\n"
    args.output.write_text(text)
    print(text, end="")


if __name__ == "__main__":
    main()
