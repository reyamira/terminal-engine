#!/usr/bin/env python3
"""Stage explicit private package recovery for the isolated native release gate."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
OPTIONS = {"TE_SDK_GIHON", "TE_SDK_GIHON_SHA256", "TE_SDK_GIHON_TRANSFER", "TE_SDK_GIHON_TRANSFER_PIN"}


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def prepare(private):
    selected = {name: value for name, value in os.environ.items() if name.startswith("TE_SDK_GIHON") and value}
    if not selected:
        return
    if selected.keys() - OPTIONS:
        raise ValueError("Local recovery accepts only TE_SDK_GIHON, SHA256, TRANSFER and TRANSFER_PIN; its store and export stay isolated")
    if not selected.get("TE_SDK_GIHON") or not re.fullmatch(r"[0-9a-f]{64}", selected.get("TE_SDK_GIHON_SHA256", "")):
        raise ValueError("Local recovery requires TE_SDK_GIHON and its independently trusted TE_SDK_GIHON_SHA256")
    transfer = selected.get("TE_SDK_GIHON_TRANSFER")
    pin = selected.get("TE_SDK_GIHON_TRANSFER_PIN")
    if bool(transfer) != bool(pin):
        raise ValueError("Supply both TE_SDK_GIHON_TRANSFER and its independently trusted TE_SDK_GIHON_TRANSFER_PIN")
    directory = private / "gihon"
    directory.mkdir(mode=0o700)
    shutil.copyfile(selected["TE_SDK_GIHON"], directory / "program")
    (directory / "program").chmod(0o700)
    if digest(directory / "program") != selected["TE_SDK_GIHON_SHA256"]:
        raise ValueError("The staged Gihon program does not match the trusted SHA-256")
    if transfer:
        shutil.copyfile(transfer, directory / "input.gihon")
        (directory / "input.gihon").chmod(0o600)
    (directory / "request.json").write_text(json.dumps({"program_sha256": selected["TE_SDK_GIHON_SHA256"], "transfer_pin": pin}) + "\n")


def node_archives(directory, environment):
    """Use only the existing image's warmed npm cache, including transitive dependencies."""
    project = directory / "node"
    project.mkdir()
    shutil.copyfile(ROOT / "crates/bindings/typescript/package.json", project / "package.json")
    subprocess.run(["npm", "install", "--offline", "--ignore-scripts", "--no-audit", "--no-fund", "--prefix", project],
                   env=environment, check=True, stdout=sys.stderr)
    packages = subprocess.check_output(["npm", "list", "--all", "--parseable", "--prefix", project], env=environment, text=True)
    archives = directory / "npm"
    archives.mkdir()
    for package in packages.splitlines():
        if Path(package) != project:
            subprocess.run(["npm", "pack", "--offline", "--ignore-scripts", "--pack-destination", archives, package],
                           env=environment, check=True, stdout=sys.stderr)
    return archives


def run(private):
    directory = private / "gihon"
    environment = {name: value for name, value in os.environ.items()
                   if not name.startswith("TE_SDK_GIHON") and name != "TE_NODE_DEPENDENCIES"}
    if not directory.exists():
        return subprocess.call(["bash", "scripts/check-native-sdks.sh"], cwd=ROOT, env=environment)
    request = json.loads((directory / "request.json").read_text())
    if digest(directory / "program") != request["program_sha256"]:
        raise ValueError("The isolated Gihon program does not match the trusted SHA-256")
    # Check the real image loader before package compilation, not on the host.
    subprocess.run([directory / "program", "--version"], env=environment, check=True)
    environment.update(TE_SDK_GIHON=str(directory / "program"), TE_SDK_GIHON_SHA256=request["program_sha256"],
                       TE_SDK_GIHON_STORE=str(directory / "store"), TE_SDK_GIHON_EXPORT=str(directory / "packages.gihon"),
                       TE_SDK_GIHON_CHECKPOINT_LOG=str(directory / "checkpoints.jsonl"))
    if request["transfer_pin"]:
        environment.update(TE_SDK_GIHON_TRANSFER=str(directory / "input.gihon"), TE_SDK_GIHON_TRANSFER_PIN=request["transfer_pin"])
    with tempfile.TemporaryDirectory(prefix="terminal-engine-node-") as temporary:
        environment["TE_NODE_DEPENDENCIES"] = str(node_archives(Path(temporary), environment))
        status = subprocess.call(["bash", "scripts/check-native-sdks.sh"], cwd=ROOT, env=environment)
    if status == 0:
        # The portable export retains the packages. Do not inventory duplicate store
        # objects or Gihon's empty working directories as release evidence.
        shutil.rmtree(directory / "store")
    return status


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("prepare", "run"))
    parser.add_argument("private", type=Path)
    args = parser.parse_args()
    try:
        if args.command == "prepare":
            prepare(args.private)
        else:
            return run(args.private)
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Local Gihon recovery failed: {error}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
