#!/usr/bin/env python3
"""Build browser SDK and standalone GNU/Linux host artifacts without publishing.

Use `check` for metadata or an existing npm archive, `notices` after a WASM build,
and `artifacts` to build both archives. Requires the pinned native inputs, Zig,
wasm32-unknown-unknown, wasm-bindgen 0.2.130, npm, GNU tar, gzip and readelf.
TERMINAL_ENGINE_GLIBC=2.28 selects cargo-zigbuild for the native binaries.
Artifact builds, npm builds and prepack hooks use the shared Gihon plan.
"""

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile

sys.dont_write_bytecode = True
from browser_package import BROWSER, MODULES, notices, validate, validate_archive
from gihon import add_arguments
from package_files import ROOT, checksums


def add_gihon_arguments(command):
    """Declare the trusted program and the graph's build, reuse and recovery modes."""
    add_arguments(command)
    group = command.add_argument_group("Gihon build, reuse and recovery")
    group.add_argument("--gihon-store", type=Path, metavar="DIR", help="local store (default: target/gihon-ci/store)")
    group.add_argument("--gihon-checkpoint-log", type=Path, metavar="FILE",
                       help="new file for the pins of finished, unvalidated outputs")
    group.add_argument("--gihon-inventory", type=Path, metavar="FILE",
                       help="save the input file records of this build to this new file")
    group.add_argument("--gihon-plan", action="store_true", help="explain what a build would do, without building")
    group.add_argument("--gihon-prior-inventory", type=Path, metavar="FILE",
                       help="with --gihon-plan: saved inventory of the --gihon-base build; name each changed file")
    pins = group.add_mutually_exclusive_group()
    pins.add_argument("--gihon-base", metavar="PIN", help="reuse unchanged outputs of this trusted build")
    pins.add_argument("--gihon-resume", metavar="CHECKPOINT", help="continue your own stopped build")
    pins.add_argument("--gihon-recover", metavar="PIN",
                      help="extract the archives of this trusted build of the current commit, without building")


def check_gihon_arguments(parser, args):
    used = {name for name, value in vars(args).items() if name.startswith("gihon") and value}
    build_only = {"gihon_checkpoint_log", "gihon_inventory", "gihon_resume"}
    if "gihon_plan" in used and used & (build_only | {"gihon_recover"}):
        parser.error("--gihon-plan does not build or recover")
    if "gihon_recover" in used and used & build_only:
        parser.error("--gihon-recover does not build")
    if "gihon_prior_inventory" in used and not {"gihon_plan", "gihon_base"} <= used:
        parser.error("--gihon-prior-inventory needs --gihon-plan and --gihon-base")
    for name in ("gihon_checkpoint_log", "gihon_inventory"):
        if name in used and os.path.lexists(getattr(args, name)):
            parser.error(f"the file already exists: {getattr(args, name)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    check = commands.add_parser("check", help="validate metadata and optionally a packed SDK without building")
    check.add_argument("--version", help="require this release version across browser manifests")
    check.add_argument("--archive", type=Path)
    commands.add_parser("notices", help="prepare SDK notices and checksums after building WASM")
    for name, description in (("build", "build and place browser WASM modules for development"),
                              ("prepack", "prepare verified npm payload without running lifecycle scripts")):
        add_gihon_arguments(commands.add_parser(name, help=description))
    package = commands.add_parser("artifacts", help="build host + Iroh archive and npm SDK tarball; never upload")
    package.add_argument("--release-version", help="require prepared release versions; omit for development previews")
    package.add_argument("--output", type=Path, default=ROOT / "target/packages")
    add_gihon_arguments(package)
    args = parser.parse_args()
    if args.command in ("artifacts", "build", "prepack"):
        check_gihon_arguments(parser, args)
    try:
        if args.command == "check":
            result = validate_archive(args.archive, args.version) if args.archive else validate(args.version)
            print(f"Validated {result['name']} {result['version']}")
        elif args.command == "notices":
            validate()
            for module, features in MODULES.items():
                destination = BROWSER / module
                if not any(destination.glob("*_bg.wasm")):
                    raise ValueError("Build browser WASM before collecting SDK notices")
                notices(destination, [(BROWSER / "Cargo.toml", "wasm32-unknown-unknown", features)])
                checksums(destination)
        elif args.command in ("build", "prepack"):
            import browser_gihon
            print(json.dumps(browser_gihon.npm(args.command, args), indent=2))
        else:
            import browser_gihon
            print(json.dumps(browser_gihon.package(args.output.resolve(), args.release_version, args), indent=2))
    except (OSError, ValueError, KeyError, tarfile.TarError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Browser package failed: {error}\n")


if __name__ == "__main__":
    main()
