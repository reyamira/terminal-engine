#!/usr/bin/env python3
"""Reuse unchanged packages of the seven native SDKs with Gihon. This path is optional.

`plan` explains which packages would be built, without running a producer.
`build` builds or reuses the packages, checks them and prints the manifest pin.
`recover` extracts packages that an earlier build made. It needs no SDK or producer tool.
`export` writes selected packages of one manifest to a portable file and prints its transfer pin.
`receive` checks such a file against the transfer pin and adds its packages to another store.

Without --product or --wrappers, each command handles all seven packages. A selected package needs only its own tools.
The normal producers do the packaging from an installed SDK. gihon_native_inputs.PACKAGES declares their inputs.
Gihon runs each producer in a private tree that contains only those inputs, so an undeclared input fails.
Supply your own trusted Gihon program with its SHA-256. Nothing is downloaded.
Keep each pin outside the store, and send a transfer pin separately from its file.
A pin selects exact bytes; it does not approve a release.
"""

import argparse
import contextlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
import native_distributions as distributions
from artifact_privacy import require_private
from gihon import Gihon, add_arguments, locked
from gihon_native_inputs import EXTERNAL, INPUTS, PACKAGES, SDK
from native_package import sdk_record, sha256, write_checksum
from package_files import ROOT
from products import DISTRIBUTIONS, TARGET, package_name

PROJECT = "terminal-engine-sdk-packages"
# The packages that the seven-SDK check makes with Gihon. It builds the C SDK itself.
WRAPPERS = tuple(language for language in PACKAGES if language != "c")

LIBRARY = "lib/libterminal_engine_interop.so.1"
# The SDK checks read these files, whichever packages are selected.
CHECKED = ("BUILD.json", LIBRARY, "lib/pkgconfig/terminal-engine.pc", "schema.json")


def copy(source, destination):
    """Copy a file, or each file of a directory. Links become files, and directories keep no read-only mode."""
    if source.is_dir():
        for entry in source.iterdir():
            copy(entry, destination / entry.name)
    else:
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(source, destination)


@contextlib.contextmanager
def external_inputs():
    """Give one command the input directory of this checkout. Gihon needs the same path each time."""
    inputs = ROOT / INPUTS
    inputs.parent.mkdir(exist_ok=True)
    with locked(inputs.with_suffix(".lock")):
        # A killed command can leave its files.
        shutil.rmtree(inputs, ignore_errors=True)
        inputs.mkdir(mode=0o700)
        try:
            yield
        finally:
            shutil.rmtree(inputs, ignore_errors=True)


def declare(prefix, gihon, languages):
    """Copy the external inputs, check the SDK and declare the packages. Return the SDK build record."""
    sdk = ROOT / SDK
    entries = {*CHECKED, *(entry for language in languages for entry in PACKAGES[language].sdk)}
    for entry in entries:
        # A selected directory already contains the entries below it.
        if entries.isdisjoint(parent.as_posix() for parent in Path(entry).parents):
            copy(prefix / entry, sdk / entry)
    # Check the private copy that Gihon reads.
    record = sdk_record(sdk, sdk / LIBRARY)
    subprocess.run([sys.executable, "-I", ROOT / "crates/c/schema.py", "check", sdk / LIBRARY, sdk / "schema.json"],
                   stdout=subprocess.DEVNULL, check=True)
    products = {}
    for language in languages:
        package = PACKAGES[language]
        paths = [sdk / entry for entry in package.sdk]
        for variable, name in package.external:
            if not os.environ.get(variable):
                raise ValueError(f"Set {variable} to build the {language} package")
            paths.append(ROOT / EXTERNAL / name)
            copy(Path(os.environ[variable]), paths[-1])
        files = {file for path in paths for file in (path, *path.rglob("*")) if file.is_file()}
        products[language] = {
            # `generated` means exact files without Git. An extracted source archive has no Git index.
            "generated": sorted({*package.sources, *(file.relative_to(ROOT).as_posix() for file in files)}),
            "isolated": True, "tools": package.tools, "target": TARGET,
            "command": ["bash", "scripts/gihon-produce.sh", *package.command]}
    gihon.input_root = ROOT
    gihon.declare(products)
    return record


def package_format(language):
    """Return the functions that name a package, read its build record and check it."""
    if language == "c":
        return distributions.c_archive_name, distributions.c_archive_record, distributions.validate_c_archive
    if language == "python":
        return distributions.wheel_name, distributions.wheel_record, distributions.validate_wheel
    build = DISTRIBUTIONS[language].metadata + "BUILD.json"
    return (lambda record: package_name(language, record["version"]),
            lambda path: json.loads(distributions.package_entries(path, language)[build]),
            lambda path, record: distributions.validate_package(path, language, record))


def extract(gihon, pin, languages, output, record=None):
    """Extract packages by their pin, check them and publish the complete directory in one step.

    Without RECORD, a package must agree with its own build record. The pin already authenticates it.
    """
    packages = {}
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=f".{output.name}.", dir=output.parent) as temporary:
        directory = Path(temporary, "packages")
        directory.mkdir()
        recovered = Path(temporary, "recovered")
        gihon.recover(pin, languages, recovered)
        for language in languages:
            name, own_record, validate = package_format(language)
            expected = record or own_record(recovered / language)
            package = (recovered / language).rename(directory / name(expected))
            package.chmod(0o644)
            validate(package, expected)
            write_checksum(package)
            packages[language] = {"file": package.name, "sha256": sha256(package)}
        directory.rename(output)
    return packages


def send(gihon, pin, languages, output, record=None):
    """Check the selected packages, then write them to one new portable file. Return its own pin and the packages.

    The file also discloses the manifest, so the privacy check covers it.
    """
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=f".{output.name}.", dir=output.parent) as temporary:
        directory, bundle, metadata = (Path(temporary, name) for name in ("packages", "bundle", "manifest.txt"))
        packages = extract(gihon, pin, languages, directory, record)
        transfer = gihon.export(pin, languages, bundle)
        # Manifests of earlier revisions contain tool versions as JSON inside JSON, not a digest.
        # Decode them, because escapes can hide a path from the check.
        toolchains = [artifact["fingerprint"]["toolchain"] for artifact in transfer["manifest"]["artifacts"].values()]
        tools = [tool for toolchain in toolchains if toolchain.startswith("{")
                 for tool in json.loads(toolchain).values()]
        metadata.write_text("\n".join([json.dumps(transfer["manifest"]), *(tool.get("version", "") for tool in tools)]))
        require_private([metadata, directory])
        # Unlike a rename, a link never replaces a file. Gihon already synced the content.
        os.link(bundle, output)
        parent = os.open(output.parent, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(parent)
        finally:
            os.close(parent)
    return transfer["digest"], packages


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("plan", "build", "recover", "export", "receive"):
        command = commands.add_parser(name)
        add_arguments(command)
        command.add_argument("--store", type=Path, default=ROOT / "target/gihon", help="local package store")
        selected = command.add_mutually_exclusive_group()
        selected.add_argument("--product", action="append", choices=PACKAGES,
                              help="select one package; repeat for more (default: all seven)")
        selected.add_argument("--wrappers", action="store_const", const=WRAPPERS, dest="product",
                              help="select the six packages other than C, as the seven-SDK check does")
        if name in ("plan", "build"):
            command.add_argument("--sdk", type=Path, required=True, help="installed native SDK prefix")
            reuse = command.add_mutually_exclusive_group()
            reuse.add_argument("--base", help="pin of a trusted earlier build; without it, build everything")
        else:
            command.add_argument("--sdk", type=Path,
                                 help="require packages of this installed SDK (default: check their own build records)")
        if name == "plan":
            command.add_argument("--prior-inventory", type=Path, metavar="FILE",
                                 help="saved inventory of the --base build; name each changed file")
        if name in ("recover", "export"):
            command.add_argument("--manifest", required=True, help="pin that a trusted build printed")
        if name == "receive":
            command.add_argument("--transfer", required=True,
                                 help="pin that the trusted export printed, not the pin of the original build")
            command.add_argument("--input", type=Path, required=True, help="portable file with exactly these packages")
        if name == "build":
            command.add_argument("--jobs", help="number of producers that can run together")
            command.add_argument("--checkpoint-log", type=Path,
                                 help="new file for the pins of finished, unvalidated packages")
            command.add_argument("--inventory", type=Path, metavar="FILE",
                                 help="save the input file records of this build to this new file")
            reuse.add_argument("--resume", metavar="CHECKPOINT",
                               help="checkpoint pin of your own stopped build, not a manifest pin")
        if name == "export":
            command.add_argument("--output", type=Path, required=True, help="new portable file")
        elif name != "plan":
            command.add_argument("--output", type=Path, required=name != "receive",
                                 help="new directory for the packages")
    args = parser.parse_args()
    # Selection keeps the declared order and changes no package identity.
    languages = [language for language in PACKAGES if not args.product or language in args.product]
    output = getattr(args, "output", None)
    try:
        for path in (output, getattr(args, "inventory", None)):
            if path and os.path.lexists(path):
                raise ValueError(f"The output already exists: {path}")
        with tempfile.TemporaryDirectory(prefix="terminal-engine-gihon-") as temporary:
            work = Path(temporary).resolve()
            gihon = Gihon(PROJECT, args.gihon, args.gihon_sha256, args.store, work)
            if args.command in ("plan", "build"):
                with external_inputs():
                    record = declare(args.sdk, gihon, languages)
                    if args.command == "plan":
                        result = gihon.plan(args.base, args.prior_inventory)
                    else:
                        build = gihon.build(args.base, args.resume, args.jobs, args.checkpoint_log)
                        packages = extract(gihon, build["digest"], languages, output.absolute(), record)
                        if args.inventory:
                            gihon.inventory(args.inventory)
                        result = {"manifest": build["digest"], "built": build["built"],
                                  "diagnostics": build["diagnostics"], "packages": packages}
            else:
                record = sdk_record(args.sdk, args.sdk / LIBRARY) if args.sdk else None
                if args.command == "export":
                    transfer, packages = send(gihon, args.manifest, languages, output.absolute(), record)
                    result = {"manifest": args.manifest, "transfer": transfer, "packages": packages}
                else:
                    pin = args.manifest if args.command == "recover" else args.transfer
                    if args.command == "receive":
                        gihon.receive(pin, languages, args.input.absolute())
                    # Without an output, check the received packages in the private directory.
                    directory = output.absolute() if output else work / "packages"
                    result = {"manifest": pin, "packages": extract(gihon, pin, languages, directory, record)}
        print(json.dumps(result, indent=2))
    except (OSError, ValueError, KeyError, shutil.Error, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Gihon packaging failed: {error}\n")


if __name__ == "__main__":
    main()
