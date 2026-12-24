#!/usr/bin/env python3
"""Shared build-free CI products. Producers never prepare Gihon or schedule another graph."""

import argparse
import hashlib
from pathlib import Path
import subprocess
import sys

sys.dont_write_bytecode = True
from products import definition
ROOT = Path(__file__).resolve().parents[1]
PREFIX = "preflight_"
COMMANDS = {
    "planning": (("python3", "-B", "scripts/test-ci.py"),
                 ("python3", "-B", "scripts/test-ci-graph.py"),
                 ("python3", "-B", "scripts/test-validation-policy.py"),
                 ("python3", "-B", "scripts/test-integration-proof.py")),
    "release": tuple(("python3", "-B", "scripts/" + name) for name in (
        "test-release-tools.py", "test-publication.py", "test-release-coordinator.py",
        "test-local-handoff.py", "test-native-graph.py", "test-native-platforms.py", "test-native-recovery.py",
        "test-browser-release.py")),
    "policy": (("python3", "-B", "scripts/repository_policy.py", "check"),
               ("python3", "-B", "scripts/test-repository-policy.py")),
    "privacy": (("python3", "-B", "scripts/test-artifact-sensitive.py"),
                ("python3", "-B", "scripts/test-artifact-privacy.py")),
    "c_abi": (("cc", "-std=c11", "-Icrates/c", "-fsyntax-only", "crates/c/abi-contract.c"),),
    "browser": (("python3", "-B", "scripts/package-browser.py", "check"),),
    "source": (("python3", "-B", "scripts/source_inventory.py", "check"),),
}


def selection(checks, workflows=False):
    """Select the same build-free checks for local and hosted requests; docs need no program."""
    if not checks and not workflows:
        return set()
    selected = {"planning"}
    selected.update(checks & {"privacy", "release", "browser", "source"})
    if "clients" in checks:
        selected.add("c_abi")
    if workflows or "workflows" in checks:
        selected.update({"workflows", "policy"})
    return {PREFIX + name for name in selected}


def declarations(files, context):
    """Contribute leaf products to the repository graph without probing or running tools."""
    scripts = {name for name in files if name.startswith("scripts/")}
    shared = set(definition(files)) | {"scripts/ci_preflight.py"}
    workflows = {name for name in files if name.startswith(".github/")}
    python = {"python": ("python3", "-I", "-c",
                         "import platform, sys; print(sys.version); print(platform.platform()); print(platform.machine())")}
    # The graph suites declare every product of the tree: they read these files, but need all other names too.
    graph = scripts | workflows | {name for name in files
                                   if name.endswith(("Cargo.toml", "Cargo.lock", "package.json", ".gitignore"))}
    names = {"paths": hashlib.sha256("\0".join(sorted(files)).encode()).hexdigest()}
    inputs = {
        "planning": graph | {name for name in files if name.startswith("crates/native/")},
        "release": graph | {"crates/native/libghostty-vt-sys/native/inputs.rs"},
        "privacy": scripts,
        "c_abi": {name for name in files if name.startswith("crates/c/")},
        "browser": scripts | {"crates/wasm/package.json"},
        "source": set(files),
        "workflows": workflows | {".actionlint.yaml", ".actionlint.yml"}.intersection(files),
        "policy": scripts | workflows,
    }
    tools = {name: dict(python) for name in inputs}
    tools["planning"]["git"] = ("git", "--version")
    tools["release"].update({"bash": ("bash", "--version"), "git": ("git", "--version"),
                             "node": ("node", "--version"), "npm": ("npm", "--version"),
                             "packaging": ("python3", "-I", "-c", "import packaging; print(packaging.__version__)")})
    tools["c_abi"].update({"cc": ("cc", "--version"), "cc_target": ("cc", "-dumpmachine")})
    tools["source"].update({"cargo": ("cargo", "--version"), "rustc": ("rustc", "-Vv"),
                            "git": ("git", "--version")})
    tools["workflows"]["actionlint"] = ("actionlint", "-version")
    tools["policy"]["yaml"] = ("python3", "-I", "-c", "import yaml; print(yaml.__version__)")
    return {PREFIX + name: {
        "generated": sorted(paths | shared), "tools": tools[name],
        **({"settings": names} if name in ("planning", "release") else {}),
        "requires": [], "target": "any", "verify": {"policy": "routine", "baseline": "none"},
        "command": ["python3", "-B", "scripts/ci_preflight.py", "produce", name],
    } for name, paths in inputs.items()}


def produce(name):
    """Run only the selected check commands. Gihon writes the verification receipt."""
    commands = COMMANDS.get(name)
    if name == "workflows":
        commands = (("actionlint", *(str(path.relative_to(ROOT))
                                     for path in sorted((ROOT / ".github/workflows").glob("*.y*ml")))),)
    for command in commands:
        subprocess.run(command, cwd=ROOT, check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("produce",))
    parser.add_argument("name", choices=(*COMMANDS, "workflows"))
    args = parser.parse_args()
    produce(args.name)


if __name__ == "__main__":
    main()
