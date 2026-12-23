#!/usr/bin/env python3
"""Reuse unchanged packages of the seven native SDKs with Gihon. This path is optional.

`plan` explains which packages would be built, without running a producer.
`build` builds or reuses the packages, checks them and prints the manifest pin.
`recover` extracts packages that an earlier build made. It needs no SDK or producer tool.

Without --product, each command handles all seven packages. A selected package needs only its own tools.
The normal producers do the packaging from an installed SDK. products.PACKAGES declares their inputs.
Each producer runs in a private tree that contains only those inputs, so an undeclared input fails.
Supply your own trusted Gihon program with its SHA-256. Nothing is downloaded.
Keep each manifest pin outside the store. A pin selects exact bytes; it does not approve a release.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
import native_distributions as distributions
from native_package import ROOT, sdk_record, sha256, write_checksum
from products import DISTRIBUTIONS, GIHON_REVISION, PACKAGES, TARGET, package_name

LIBRARY = "lib/libterminal_engine_interop.so.1"
# The SDK checks read these files, whichever packages are selected.
CHECKED = ("BUILD.json", LIBRARY, "lib/pkgconfig/terminal-engine.pc", "schema.json")


class Gihon:
    """One trusted Gihon program with the caller's store and a private working directory."""

    def __init__(self, program, digest, store, work):
        data = program.read_bytes()
        actual = hashlib.sha256(data).hexdigest()
        if actual != digest:
            raise ValueError(f"Gihon is not the trusted program: expected SHA-256 {digest}, found {actual}")
        # Run the checked bytes, not a path that can change after the check.
        self.program = work / "gihon"
        self.program.write_bytes(data)
        self.program.chmod(0o700)
        self.store = store.absolute()
        self.config = work / "Gihon.toml"
        # Producers inherit this environment. A caller's other settings cannot change a package.
        self.environment = {"PATH": os.environ["PATH"], "HOME": str(work), "TMPDIR": str(work)}

    def declare(self, products):
        """Write the product graph. PRODUCTS maps each language to its input files and toolchain."""
        lines = ['project = "terminal-engine-sdk-packages"']
        for language, (files, toolchain) in products.items():
            command = ["bash", f"{language}/scripts/gihon-produce.sh", *PACKAGES[language].command]
            lines.append(f"[products.{language}]")
            # `generated` means exact files without Git. An extracted source archive has no Git index.
            for key, value in (("generated", files), ("toolchain", toolchain),
                               ("target", TARGET), ("command", command)):
                lines.append(f"{key} = {json.dumps(value, ensure_ascii=False)}")
        self.config.write_text("\n".join(lines) + "\n")

    def run(self, *arguments):
        result = subprocess.run([self.program, "--config", self.config, "--store", self.store, *arguments],
                                env=self.environment, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE)
        if result.returncode:
            raise ValueError(f"gihon {arguments[0]} stopped with status {result.returncode}")
        return json.loads(result.stdout)


def copy(source, destination, copy_file=shutil.copy):
    destination.parent.mkdir(parents=True, exist_ok=True)
    if source.is_dir():
        shutil.copytree(source, destination, copy_function=copy_file)
    else:
        copy_file(source, destination)


def tool_identity(command, environment):
    """Identify one tool by its exact program and, if the command has arguments, by their output."""
    program = shutil.which(command[0])
    if not program:
        raise ValueError(f"Missing required tool: {command[0]}")
    identity = {"sha256": sha256(Path(program))}
    if len(command) > 1:
        identity["version"] = subprocess.run(
            [program, *command[1:]], cwd=environment["HOME"], env=environment, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, text=True, check=True).stdout.strip()
    return identity


def stage(prefix, work, gihon, languages):
    """Give each producer a private tree with only its declared inputs. Return the SDK build record."""
    sdk = work / "sdk"
    entries = {*CHECKED, *(entry for language in languages for entry in PACKAGES[language].sdk)}
    for entry in entries:
        # A selected directory already contains the entries below it.
        if entries.isdisjoint(parent.as_posix() for parent in Path(entry).parents):
            copy(prefix / entry, sdk / entry)
    # Check the private copy that the producers use.
    record = sdk_record(sdk, sdk / LIBRARY)
    subprocess.run([sys.executable, "-I", ROOT / "crates/c/schema.py", "check", sdk / LIBRARY, sdk / "schema.json"],
                   stdout=subprocess.DEVNULL, check=True)
    products = {}
    for language in languages:
        package, tree = PACKAGES[language], work / language
        for source in package.sources:
            copy(ROOT / source, tree / source)
        for entry in package.sdk:
            copy(sdk / entry, tree / "sdk" / entry, os.link)
        for variable, name in package.external:
            if not os.environ.get(variable):
                raise ValueError(f"Set {variable} to build the {language} package")
            copy(Path(os.environ[variable]), tree / name)
        files = sorted(path.relative_to(work).as_posix() for path in tree.rglob("*") if path.is_file())
        tools = {command[0]: tool_identity(command, gihon.environment) for command in package.tools}
        products[language] = files, json.dumps(tools, sort_keys=True)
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


def export(gihon, pin, languages, output, record=None):
    """Extract packages by their pin, check them and publish the complete directory in one step.

    Without RECORD, a package must agree with its own build record. The pin already authenticates it.
    """
    packages = {}
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=f".{output.name}.", dir=output.parent) as temporary:
        directory = Path(temporary, "packages")
        directory.mkdir()
        for language in languages:
            recovered = Path(temporary, language)
            gihon.run("recover", "--manifest", pin, "--product", language, "--output", recovered)
            name, own_record, validate = package_format(language)
            expected = record or own_record(recovered)
            package = recovered.rename(directory / name(expected))
            package.chmod(0o644)
            validate(package, expected)
            write_checksum(package)
            packages[language] = {"file": package.name, "sha256": sha256(package)}
        directory.rename(output)
    return packages


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("plan", "build", "recover"):
        command = commands.add_parser(name)
        command.add_argument("--gihon", type=Path, required=True,
                             help=f"trusted program built from private Gihon revision {GIHON_REVISION}")
        command.add_argument("--gihon-sha256", required=True, help="its SHA-256 from your own record")
        command.add_argument("--store", type=Path, default=ROOT / "target/gihon", help="local package store")
        command.add_argument("--product", action="append", choices=PACKAGES,
                             help="select one package; repeat for more (default: all seven)")
        if name == "recover":
            command.add_argument("--manifest", required=True, help="pin that a trusted build printed")
        else:
            command.add_argument("--sdk", type=Path, required=True, help="installed native SDK prefix")
            reuse = command.add_mutually_exclusive_group()
            reuse.add_argument("--base", help="pin of a trusted earlier build; without it, build everything")
        if name == "build":
            command.add_argument("--jobs", help="number of producers that can run together")
            command.add_argument("--checkpoint-log", type=Path,
                                 help="new file for the pins of finished, unvalidated packages")
            reuse.add_argument("--resume", metavar="CHECKPOINT",
                               help="checkpoint pin of your own stopped build, not a manifest pin")
        if name != "plan":
            command.add_argument("--output", type=Path, required=True, help="new directory for the packages")
    args = parser.parse_args()
    # Selection keeps the declared order and changes no package identity.
    languages = [language for language in PACKAGES if not args.product or language in args.product]
    try:
        if args.command != "plan" and os.path.lexists(args.output):
            raise ValueError(f"The output already exists: {args.output}")
        with tempfile.TemporaryDirectory(prefix="terminal-engine-gihon-") as temporary:
            work = Path(temporary).resolve()
            gihon = Gihon(args.gihon, args.gihon_sha256, args.store, work)
            if args.command == "recover":
                # Gihon reads only the product names here. It requires the other fields.
                gihon.declare({language: (["unused"], "unused") for language in languages})
                result = {"manifest": args.manifest,
                          "packages": export(gihon, args.manifest, languages, args.output.absolute())}
            else:
                record = stage(args.sdk, work, gihon, languages)
                options = [part for name in ("base", "resume", "jobs", "checkpoint_log")
                           if (value := getattr(args, name, None)) is not None
                           for part in ("--" + name.replace("_", "-"), value)]
                if args.command == "plan":
                    plan = gihon.run("plan", *options)["products"]
                    result = {language: {key: decision[key] for key in ("action", "reasons")}
                              for language, decision in plan.items()}
                else:
                    build = gihon.run("build", *options)
                    packages = export(gihon, build["digest"], languages, args.output.absolute(), record)
                    result = {"manifest": build["digest"], "built": build["built"], "packages": packages}
        print(json.dumps(result, indent=2))
    except (OSError, ValueError, KeyError, shutil.Error, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Gihon packaging failed: {error}\n")


if __name__ == "__main__":
    main()
