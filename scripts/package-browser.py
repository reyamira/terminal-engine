#!/usr/bin/env python3
"""Build browser SDK and standalone GNU/Linux host artifacts without publishing.

Use `check` for metadata or an existing npm archive, `notices` after a WASM build,
and `artifacts` to build both archives. Requires the pinned native inputs, Zig,
wasm32-unknown-unknown, wasm-bindgen 0.2.130, npm, GNU tar, gzip and readelf.
TERMINAL_ENGINE_GLIBC=2.28 selects cargo-zigbuild for the native binaries.
`artifacts --gihon` reuses unchanged outputs with your own trusted private program. It is optional.
"""

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile

sys.dont_write_bytecode = True
from browser_package import BROWSER, MODULES, notices, validate, validate_archive
import browser_stages as stages
from package_files import ROOT, checksums


def artifacts(output, release_version):
    stages.preflight(release_version)
    # npm runs the build in the package directory, so a relative cache path must not depend on it.
    os.environ["CARGO_TARGET_DIR"] = str(Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target/graphics")).resolve())
    # License collection needs target-specific crates too, not only those compiled here.
    for path in (BROWSER / "Cargo.toml", BROWSER / "host/Cargo.toml"):
        stages.run("cargo", "fetch", "--locked", "--manifest-path", path)
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".browser-", dir=output) as temporary:
        stage = Path(temporary)
        packed, binaries, host = stage / "npm", stage / "bin", stage / "host"
        packed.mkdir()
        binaries.mkdir()
        # npm owns its tarball format and runs the build + notice prepack hook.
        stages.run("npm", "pack", "--silent", "--ignore-scripts=false", "--pack-destination", packed, cwd=BROWSER)
        archives = list(packed.glob("*.tgz"))
        if len(archives) != 1:
            raise ValueError("Expected one browser npm package")
        stages.build_host(BROWSER / "example/pkg", binaries)
        commit = stages.run("git", "rev-parse", "HEAD", capture=True).strip()
        dirty = bool(stages.run("git", "status", "--porcelain", "--untracked-files=all", capture=True))
        stages.pack_host(binaries, host, commit, dirty)
        checksum_path = stages.finish(archives[0], host, output, release_version)
    print(checksum_path)
    print(checksum_path.read_text(), end="")


def add_gihon_arguments(command):
    """Declare the optional reuse of unchanged outputs. Every option here needs --gihon."""
    group = command.add_argument_group("optional reuse with a private Gihon program")
    group.add_argument("--gihon", type=Path, metavar="PROGRAM", help="trusted program; see docs/distribution.md")
    group.add_argument("--gihon-sha256", metavar="DIGEST", help="its SHA-256 from your own record")
    group.add_argument("--gihon-store", type=Path, metavar="DIR", help="local store (default: target/gihon-browser/store)")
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
    if used and not {"gihon", "gihon_sha256"} <= used:
        parser.error("the --gihon options need both --gihon and --gihon-sha256")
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
    package = commands.add_parser("artifacts", help="build host + Iroh archive and npm SDK tarball; never upload")
    package.add_argument("--release-version", help="require prepared release versions; omit for development previews")
    package.add_argument("--output", type=Path, default=ROOT / "target/packages")
    add_gihon_arguments(package)
    args = parser.parse_args()
    if args.command == "artifacts":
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
        elif args.gihon:
            import browser_gihon
            print(json.dumps(browser_gihon.package(args.output.resolve(), args.release_version, args), indent=2))
        else:
            artifacts(args.output.resolve(), args.release_version)
    except (OSError, ValueError, KeyError, tarfile.TarError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Browser package failed: {error}\n")


if __name__ == "__main__":
    main()
