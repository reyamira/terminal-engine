#!/usr/bin/env python3
"""Probe the host tools of the tool products. Gihon runs this inside each product's isolated tree.

Import only build_identity and cargo_inputs, so that graph changes do not rebuild the compiled binaries.
"""

import json
from pathlib import Path
import subprocess
import sys

sys.dont_write_bytecode = True
import build_identity
from cargo_inputs import digest


def external_digest(source):
    """Identify external source bytes without hashing its compiler outputs or Git metadata."""
    source = Path(source)
    listing = subprocess.check_output([sys.executable, "-B", source / "scripts/source_inventory.py", "list"],
                                      cwd=source, text=True).splitlines()
    return digest((path, source / path) for path in listing)


def probe(kind, target, *arguments):
    """Probe real compilers, external source content and the native inputs they consume."""
    result = {"python": {"version": sys.version, "program": build_identity.file_digest(sys.executable)},
              "bash": build_identity.selected("bash", "--version")}
    if kind == "archive":
        for tool in ("tar", "gzip"):
            result[tool] = build_identity.selected(tool, "--version")
    elif kind == "tools":
        result["readelf"] = build_identity.selected("readelf", "--version")
        if arguments[0]:
            result["cargo_zigbuild"] = {
                "program": build_identity.selected("cargo-zigbuild"),
                "version": subprocess.check_output(["cargo", "zigbuild", "--version"], text=True).strip()}
    elif arguments[0]:
        result["source"] = external_digest(arguments[0])
    print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    probe(*sys.argv[1:])
