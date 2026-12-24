#!/usr/bin/env python3
"""Shared build-free CI products. Producers never prepare Gihon or schedule another graph."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys

sys.dont_write_bytecode = True
from products import definition
ROOT = Path(__file__).resolve().parents[1]
PREFIX = "preflight_"
COMMANDS = {
    "planning": (("python3", "-B", "scripts/test-ci.py"),),
    "release": (("python3", "-B", "scripts/test-release-tools.py"),),
    "privacy": (("python3", "-B", "scripts/test-artifact-sensitive.py"),
                ("python3", "-B", "scripts/test-artifact-privacy.py")),
    "c_abi": (("cc", "-std=c11", "-Icrates/c", "-fsyntax-only", "crates/c/abi-contract.c"),),
    "browser": (("python3", "-B", "scripts/package-browser.py", "check"),),
    "source": (("python3", "-B", "scripts/source_inventory.py", "check"),),
}


def selection(checks, workflows=False):
    """Select the same preflight checks for a local diff or a hosted event."""
    selected = {"planning"}
    selected.update(checks & {"privacy", "release", "browser", "source"})
    if "clients" in checks:
        selected.add("c_abi")
    if workflows:
        selected.add("workflows")
    return {PREFIX + name for name in selected}


def declarations(files, context):
    """Contribute leaf products to the repository graph without probing or running tools."""
    scripts = {name for name in files if name.startswith("scripts/")}
    shared = set(definition(files)) | {"scripts/ci_preflight.py"}
    workflows = {name for name in files if name.startswith(".github/")}
    python = {"python": ("python3", "-I", "-c",
                         "import platform, sys; print(sys.version); print(platform.platform()); print(platform.machine())")}
    inputs = {
        "planning": scripts | workflows | {name for name in files if name.startswith("crates/native/")
                                             or name.endswith(("Cargo.toml", "Cargo.lock"))},
        "release": scripts,
        "privacy": scripts,
        "c_abi": {name for name in files if name.startswith("crates/c/")},
        "browser": scripts | {"crates/wasm/package.json"},
        "source": set(files),
        "workflows": workflows | {".actionlint.yaml", ".actionlint.yml"}.intersection(files),
    }
    tools = {name: dict(python) for name in inputs}
    tools["planning"]["git"] = ("git", "--version")
    tools["release"]["bash"] = ("bash", "--version")
    tools["c_abi"].update({"cc": ("cc", "--version"), "cc_target": ("cc", "-dumpmachine")})
    tools["source"].update({"cargo": ("cargo", "--version"), "rustc": ("rustc", "-Vv"),
                            "git": ("git", "--version")})
    tools["workflows"]["actionlint"] = ("actionlint", "-version")
    return {PREFIX + name: {
        "generated": sorted(paths | shared), "tools": tools[name],
        "requires": [], "target": "any", "verify": {"policy": "routine", "baseline": "none"},
        "command": ["python3", "-B", "scripts/ci_preflight.py", "produce", name],
    } for name, paths in inputs.items()}


def produce(name):
    """Run only the selected check commands, then write an explicit completion receipt."""
    commands = COMMANDS.get(name)
    if name == "workflows":
        commands = (("actionlint", *(str(path.relative_to(ROOT))
                                     for path in sorted((ROOT / ".github/workflows").glob("*.yml")))),)
    for command in commands:
        subprocess.run(command, cwd=ROOT, check=True)
    output = Path(os.environ["GIHON_OUTPUT"])
    output.write_text(json.dumps({"check": PREFIX + name, "status": "passed"}) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("produce",))
    parser.add_argument("name", choices=(*COMMANDS, "workflows"))
    args = parser.parse_args()
    produce(args.name)


if __name__ == "__main__":
    main()
