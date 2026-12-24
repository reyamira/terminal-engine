#!/usr/bin/env python3
"""Build, check and recover the seven native SDK packages with Gihon.

`plan` explains which products would be built, without running a producer.
`build` compiles the engine if necessary and makes the packages, without the client checks.
`check` also compiles and runs the clients of all seven SDKs, and saves them as a baseline for later releases.
`recover` extracts packages that an earlier build made. It needs no source or producer tool.
`export` and `receive` move the packages of one manifest, or with --completed all finished work, to another store.

gihon_native_inputs.py declares the products and native_stages.py produces them. Gihon schedules them, runs each one
in a private tree of its declared inputs, and reuses it while its inputs, tools and dependencies stay the same.
The pins of this store's own builds are in pins.json beside the store. A later command reuses their finished products,
also after a failure. Send a transfer pin separately from its file. A pin selects exact bytes; it approves no release.
"""

import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

sys.dont_write_bytecode = True
import cargo_inputs
import gihon_history
import gihon_native_inputs as inputs
import native_distributions as distributions
from artifact_privacy import require_private
from build_lock import build_lock
from gihon import Gihon, add_arguments, locked
from native_package import sha256, write_checksum
from package_files import ROOT
from products import CLIENTS, DISTRIBUTIONS, package_name

PROJECT = "terminal-engine-native-sdk"
STORE = ROOT / "target/gihon-native/store"
TOOLCHAIN = ROOT / "target/native-language-toolchain"
# Most checks wait for processes and terminals, not for a CPU. Cargo has its own limit, CARGO_BUILD_JOBS.
JOBS = 8
# Every other caller setting stays outside the producers. The ones that can change a product are in its identity.
INHERITED = (
    "HOME", "RUSTUP_TOOLCHAIN", "CARGO_BUILD_JOBS", "CARGO_PROFILE_RELEASE_OPT_LEVEL", "CC", "CXX",
    "GO_LICENSE_FILE", "LIBGHOSTTY_VT_SYS_CPU", "LIBGHOSTTY_VT_SYS_OPTIMIZE", "NODE_INCLUDE_DIR", "SOURCE_DATE_EPOCH",
    "TE_CI_KOTLIN_SINGLE", "TE_CI_LLD", "TE_CI_SWIFT_ONONE", "TE_CI_VT_MANIFEST_SHA256", "TE_SDK_SWIFT_RUNTIME_PATH",
    "npm_config_offline")
BASELINES = {"saved": "TE_SDK_BASELINE", "first": "TE_SDK_BASELINE_FIRST", "latest": "TE_SDK_BASELINE_LATEST"}


def source_state():
    """Return the commit and whether the checkout differs from it."""
    def git(*arguments):
        return subprocess.check_output(["git", *arguments], cwd=ROOT, text=True).strip()
    return git("rev-parse", "HEAD"), bool(git("status", "--porcelain", "--untracked-files=all"))


def absolute(value):
    """Resolve a caller's relative path from the repository root, because producers run in another directory."""
    return (ROOT / value).resolve()


def producer_environment(state):
    """Return the complete environment of the tool probes and producers."""
    environment = {name: os.environ[name] for name in INHERITED if os.environ.get(name)}
    if os.environ.get("GHOSTTY_SOURCE_DIR"):
        raise ValueError("Unset GHOSTTY_SOURCE_DIR; the packages need the pinned native sources")
    imported_vt = os.environ.get("TE_CI_VT")
    # These defaults are the ones of native-build-env.sh for the checkout.
    sources = absolute(os.environ.get("TE_NATIVE_SOURCE_DIR") or "target/sources")
    paths = {
        "CARGO_HOME": None, "RUSTUP_HOME": None, "TE_CI_VT": None,
        "npm_config_cache": Path.home() / ".npm",
        "DOTNET_ROOT": TOOLCHAIN / "dotnet", "JAVA_HOME": TOOLCHAIN / "jdk",
        "JNA_JAR": TOOLCHAIN / "downloads/jna-5.18.1.jar"}
    if not imported_vt:
        paths |= {"GHOSTTY_SOURCE_ARCHIVE": sources / "ghostty.tar.gz", "GHOSTTY_ZIG_SYSTEM_DIR": sources / "deps"}
        environment["ZIG_GLOBAL_CACHE_DIR"] = str(absolute(
            os.environ.get("ZIG_GLOBAL_CACHE_DIR") or "target/zig-global-cache"))
    for name, default in paths.items():
        value = os.environ.get(name)
        if value or default and (default.exists() or name == "npm_config_cache"):
            environment[name] = str(absolute(value or default))

    path = [str(ROOT / entry) for entry in os.environ["PATH"].split(os.pathsep)]
    path = [*(f"{environment[name]}{suffix}" for name, suffix in (("DOTNET_ROOT", ""), ("JAVA_HOME", "/bin"))
              if name in environment), str(TOOLCHAIN / "kotlinc/bin"), *path]
    # The producers run python3 from PATH. It must be this interpreter, because the wheel tools belong to it.
    interpreter = Path(sys.executable).with_name("python3")
    if shutil.which("python3", path=os.pathsep.join(path)) != str(interpreter):
        path.insert(0, str(interpreter.parent))
    path = os.pathsep.join(path)
    programs = state / "bin"
    shutil.rmtree(programs, ignore_errors=True)
    programs.mkdir()
    # rustup can select a toolchain by directory, but probes and producers run in different ones.
    rust = Path(subprocess.check_output(["rustc", "--print", "sysroot"], cwd=ROOT, text=True,
                                        env={**environment, "PATH": path}).strip(), "bin")
    for tool in ("cargo", "rustc"):
        (programs / tool).symlink_to(rust / tool)
    if not imported_vt:
        zig = os.environ.get("ZIG") or "zig"
        zig = shutil.which(ROOT / zig if "/" in zig else zig, path=path)
        if not zig:
            raise ValueError("Missing required tool: zig")
        (programs / "zig").symlink_to(Path(zig).resolve())
    # Compiler flags contain TMPDIR. A stable directory keeps the Cargo cache usable. On the store's filesystem,
    # Gihon can also share the blocks of large dependency files.
    temporary = state / "tmp"
    shutil.rmtree(temporary, ignore_errors=True)
    temporary.mkdir()
    return {**environment, "PATH": f"{programs}{os.pathsep}{path}", "TMPDIR": str(temporary),
            "TE_NATIVE_SCRATCH": os.environ.get("TMPDIR") or "/tmp", "TE_NATIVE_LOG_LOCK": str(state / "log.lock"),
            "TE_NATIVE_CHECKOUT": str(ROOT),
            "TE_NATIVE_BUILD_EPOCH": os.environ.get("TE_NATIVE_BUILD_EPOCH") or "315532800",
            "CARGO_TARGET_DIR": str(absolute(os.environ.get("CARGO_TARGET_DIR") or state / "build")),
            "CARGO_INCREMENTAL": "0", "CARGO_NET_OFFLINE": "true", "LANG": "C.UTF-8", "GOTOOLCHAIN": "local",
            "DOTNET_CLI_TELEMETRY_OPTOUT": "1", "DOTNET_NOLOGO": "1", "PYTHONDONTWRITEBYTECODE": "1"}


def zig_packages(directory):
    """Identify the unpacked Zig packages. Zig reads them by name and does not check their content again."""
    if not directory:
        return "pinned downloads"
    directory, digest, files = Path(directory), hashlib.sha256(), []
    for path in sorted(directory.rglob("*")):
        name = path.relative_to(directory).as_posix()
        if path.is_symlink():
            digest.update(json.dumps([name, os.readlink(path)]).encode())
        # The archives beside the packages are only the cache of `zig build --fetch`.
        elif path.is_file() and not (path.parent == directory and name.endswith(".tar.gz")):
            files.append((name, path))
    digest.update(cargo_inputs.digest(files).encode())
    return digest.hexdigest()


def external_settings(names, gihon):
    """Return the digests of the content outside the input trees that the selected products read."""
    environment, settings = gihon.environment, {}
    for name in names:
        if name == "cargo_configuration":
            settings[name] = cargo_inputs.configuration_digest(environment, ROOT, gihon.store / "trees")
        elif name == "zig_packages":
            settings[name] = zig_packages(environment.get("GHOSTTY_ZIG_SYSTEM_DIR"))
        elif name == "jna":
            if "JNA_JAR" not in environment:
                raise ValueError("Set JNA_JAR to a JNA runtime jar")
            settings[name] = sha256(Path(environment["JNA_JAR"]))
    return settings


def flag(name):
    value = os.environ.get(name) or "0"
    if value not in ("0", "1"):
        raise ValueError(f"{name} must be 0 or 1")
    return value == "1"


def preserved_baselines(environment):
    """Check the caller's trusted archives before any long build. Return the digest and languages of each role."""
    baselines = {}
    for role, variable in BASELINES.items():
        if not os.environ.get(variable):
            continue
        archive = Path(os.environ[variable]).absolute()
        digest = sha256(archive)
        if archive.with_name(archive.name + ".sha256").read_text().split() != [digest, archive.name]:
            raise ValueError(f"Baseline checksum mismatch: {archive}")
        with tarfile.open(archive, "r|gz") as bundle:
            for member in bundle:
                if member.name == "terminal-engine-sdk-baseline/baseline.json" and member.isfile():
                    languages = json.load(bundle.extractfile(member))["languages"]
                    break
            else:
                raise ValueError(f"{archive} has no saved language clients")
        if not languages or not set(languages) <= set(CLIENTS):
            raise ValueError(f"{archive} preserves unknown language clients")
        baselines[role] = digest, tuple(languages)
        environment[f"TE_SDK_BASELINE_{role.upper()}"] = str(archive)
    if ("first" in baselines) != ("latest" in baselines):
        raise ValueError("Supply both TE_SDK_BASELINE_FIRST and TE_SDK_BASELINE_LATEST")
    return baselines


def closure(products, selected):
    pending, found = list(selected), set()
    while pending:
        name = pending.pop()
        if name not in products:
            raise ValueError(f"Unknown product: {name}")
        if name not in found:
            found.add(name)
            pending += products[name].dependencies
    return found


@contextlib.contextmanager
def graph(args, selected, work):
    """Declare the selected products and what they need. One command at a time uses the Cargo and input directories."""
    state = args.store.absolute().parent
    state.mkdir(parents=True, exist_ok=True)
    target = {"CARGO_TARGET_DIR": str(absolute(os.environ.get("CARGO_TARGET_DIR") or state / "build")),
              "TE_BUILD_LOCK_FD": os.environ.get("TE_BUILD_LOCK_FD", "")}
    with build_lock(ROOT, target) as target_lock, locked(state / "lock") as state_lock:
        environment = producer_environment(state)
        products = inputs.declarations(ROOT, preserved_baselines(environment), flag("TE_SDK_REQUIRE_BASELINES"),
                                       flag("TE_SDK_BASELINE_BOOTSTRAP"), "TE_CI_VT" in environment)
        names = closure(products, selected)
        gihon = Gihon(PROJECT, args.gihon, args.gihon_sha256, args.store, work, environment)
        # Producers inherit both locks, so these also cover producers that outlive a killed command.
        gihon.pass_fds = (target_lock, state_lock)
        gihon.input_root = ROOT
        gihon.commit, dirty = source_state()
        external = {name for product in names for name in products[product].external}
        settings = external_settings(external, gihon)
        gihon.declare({name: inputs.fields(ROOT, product, settings, dirty)
                       for name, product in products.items() if name in names})

        def require_unchanged():
            if source_state() != (gihon.commit, dirty) or external_settings(external, gihon) != settings:
                raise ValueError("The source, its commit or an external input changed. Start the command again")
        yield gihon, require_unchanged


def history(store):
    return store.absolute().parent / "pins.json"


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


def name_packages(recovered, languages, directory):
    """Give the recovered packages their file names and check them. With the C package, all must have its record."""
    directory.mkdir()
    packages, record = {}, None
    for language in sorted(languages, key=lambda language: language != "c"):
        name, own_record, validate = package_format(language)
        expected = record or own_record(recovered / language)
        if language == "c":
            record = expected
        package = (recovered / language).rename(directory / name(expected))
        package.chmod(0o644)
        validate(package, expected)
        write_checksum(package)
        packages[language] = {"file": package.name, "sha256": sha256(package)}
    return packages


@contextlib.contextmanager
def published(output):
    """Yield a private directory that appears as OUTPUT only if everything succeeds."""
    output = output.absolute()
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=f".{output.name}.", dir=output.parent) as temporary:
        directory = Path(temporary, "output")
        yield directory, Path(temporary)
        directory.rename(output)


def extract(gihon, pin, languages, output):
    """Extract packages by their pin, check them and publish the complete directory in one step."""
    with published(output) as (directory, work):
        gihon.recover(pin, languages, work / "recovered")
        return name_packages(work / "recovered", languages, directory)


def deliver(gihon, build, output):
    """Publish the packages, reports and baseline of one completely checked build."""
    pin = build["digest"]
    with published(output) as (directory, work):
        recovered = work / "recovered"
        gihon.recover(pin, (*CLIENTS, "reports", "baseline"), recovered)
        directory.mkdir()
        packages = name_packages(recovered, CLIENTS, directory / "packages")
        for product, names in (("reports", inputs.REPORTS), ("baseline", inputs.BASELINE)):
            for name in names:
                (recovered / product / name).rename(directory / name)
                (directory / name).chmod(0o600 if product == "baseline" else 0o644)
        result = {"manifest": pin, "built": build["built"], "diagnostics": build["diagnostics"], "packages": packages}
        (directory / "result.json").write_text(json.dumps(result, indent=2) + "\n")
    return result


def send(gihon, pin, languages, output):
    """Check the selected packages, then write them to one new portable file. Return its own pin and the packages.

    The file also discloses the manifest, so the privacy check covers it.
    """
    with tempfile.TemporaryDirectory(prefix=f".{output.name}.", dir=output.parent) as temporary:
        directory, bundle, metadata = (Path(temporary, name) for name in ("packages", "bundle", "manifest.txt"))
        packages = extract(gihon, pin, languages, directory)
        transfer = gihon.export(pin, languages, bundle)
        metadata.write_text(json.dumps(transfer["manifest"]))
        require_private([metadata, directory])
        # Unlike a rename, a link never replaces a file. Gihon already synced the content.
        os.link(bundle, output)
    return transfer["digest"], packages


def send_completed(gihon, output):
    """Export the finished work of the newest build. After a success, only the part that every commit can reuse.

    This is private build state for another run of the same checks, not a package transfer.
    """
    builds = gihon_history.pins(history(gihon.store))
    for pin in builds[:1]:
        manifests = gihon.store / "manifests" / f"{pin}.json"
        failed = not manifests.is_file()
        record = gihon.store / "checkpoints" / f"{pin}.json" if failed else manifests
        artifacts = json.loads(record.read_text())["artifacts"]

        def bound(name):
            artifact = artifacts[name]
            return "commit" in artifact["fingerprint"] or any(map(bound, artifact["dependencies"]))

        products = sorted(name for name in artifacts if failed or not bound(name))
        if products:
            transfer = gihon.export(pin, products, output, checkpoint=failed)
            return {"transfer": transfer["digest"], "products": products}
    return {"transfer": None, "products": []}


def parse_arguments():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("plan", "build", "check", "recover", "export", "receive"):
        command = commands.add_parser(name)
        add_arguments(command)
        command.add_argument("--store", type=Path, default=os.environ.get("TE_SDK_GIHON_STORE") or STORE,
                             help="local store (default: TE_SDK_GIHON_STORE or target/gihon-native/store)")
        choice = {"plan": "plan one product of the graph, for example check_go or baseline (default: all packages)",
                  "check": "run only this product of the graph, for example check_go"}
        command.add_argument("--product", action="append", default=[],
                             help=choice.get(name, "select one package (default: all seven)") + "; repeat for more")
        if name in ("plan", "build", "check"):
            command.add_argument("--base", action="append", default=[], metavar="PIN",
                                 help="also reuse this trusted manifest or checkpoint; repeat for more")
        if name == "plan":
            command.add_argument("--prior-inventory", type=Path, metavar="FILE",
                                 help="saved inventory of the only --base build; name each changed file")
        if name in ("build", "check"):
            command.add_argument("--jobs", type=int, default=JOBS, help="producers that can run together (default: 8)")
            command.add_argument("--inventory", type=Path, metavar="FILE",
                                 help="save the input file records of this build to this new file")
        if name in ("export", "receive"):
            command.add_argument("--completed", action="store_true",
                                 help="move all finished work instead of checked packages")
        if name in ("recover", "export"):
            command.add_argument("--manifest", required=name == "recover", help="pin that a trusted build printed")
        if name == "receive":
            command.add_argument("--transfer", required=True,
                                 help="pin that the trusted export printed, not the pin of the original build")
            command.add_argument("--input", type=Path, required=True, help="portable file with exactly these products")
        if name == "export":
            command.add_argument("--output", type=Path, required=True, help="new portable file")
        elif name != "plan":
            command.add_argument("--output", type=Path, required=name in ("build", "recover"),
                                 help="new directory for the results")
    args = parser.parse_args()
    if args.command == "check":
        if bool(args.product) == bool(args.output):
            parser.error("check needs --output for all SDKs, or --product for single checks")
    elif args.command != "plan" and not getattr(args, "completed", False) and not set(args.product) <= set(CLIENTS):
        parser.error(f"--product must be one of: {', '.join(CLIENTS)}")
    if args.command == "export" and bool(args.manifest) == args.completed:
        parser.error("export needs either --manifest or --completed")
    if args.command == "export" and args.completed and args.product:
        parser.error("export --completed selects its products itself")
    if args.command == "receive" and args.completed and (args.output or not args.product):
        parser.error("receive --completed needs the exported --product names and no --output")
    return parser, args


def execute(args, work):
    if args.command in ("plan", "build", "check"):
        whole = args.command == "check" and not args.product
        selected = ("baseline",) if whole else tuple(args.product or CLIENTS)
        with graph(args, selected, work) as (gihon, require_unchanged):
            record = history(args.store)
            if args.command == "plan":
                # Gihon compares a saved inventory with one base only.
                bases = args.base if args.prior_inventory else [
                    pin for pin in dict.fromkeys((*gihon_history.pins(record), *args.base))
                    if any((gihon.store / kind / f"{pin}.json").is_file() for kind in ("manifests", "checkpoints"))]
                return gihon.plan(bases, args.prior_inventory, selected)
            # One failing SDK must not hide the results of the others.
            build = gihon_history.build_recorded(gihon, record, selected, args.jobs, args.base, keep_going=True)
            print(f"Native manifest: {build['digest']}", file=sys.stderr)
            require_unchanged()
            if args.inventory:
                gihon.inventory(args.inventory, selected)
            if whole:
                return deliver(gihon, build, args.output)
            result = {"manifest": build["digest"], "built": build["built"], "diagnostics": build["diagnostics"]}
            if args.command == "build":
                result["packages"] = extract(gihon, build["digest"], selected, args.output)
            return result
    gihon = Gihon(PROJECT, args.gihon, args.gihon_sha256, args.store, work)
    languages = tuple(language for language in CLIENTS if not args.product or language in args.product)
    if args.command == "recover":
        return {"manifest": args.manifest, "packages": extract(gihon, args.manifest, languages, args.output)}
    if args.command == "export":
        if args.completed:
            return send_completed(gihon, args.output.absolute())
        transfer, packages = send(gihon, args.manifest, languages, args.output.absolute())
        return {"manifest": args.manifest, "transfer": transfer, "packages": packages}
    if args.completed:
        state = gihon.store.parent
        state.mkdir(parents=True, exist_ok=True)
        with locked(state / "lock"):
            gihon.receive(args.transfer, args.product, args.input.absolute(), checkpoint=True)
            gihon_history.remember(history(args.store), args.transfer, args.product)
        return {"transfer": args.transfer, "products": args.product}
    gihon.receive(args.transfer, languages, args.input.absolute())
    # Without an output, check the received packages in the private directory.
    return {"manifest": args.transfer,
            "packages": extract(gihon, args.transfer, languages, args.output or work / "packages")}


def main():
    parser, args = parse_arguments()
    try:
        for path in (getattr(args, "output", None), getattr(args, "inventory", None)):
            if path and os.path.lexists(path):
                raise ValueError(f"The output already exists: {path}")
        with tempfile.TemporaryDirectory(prefix="terminal-engine-gihon-") as temporary:
            print(json.dumps(execute(args, Path(temporary).resolve()), indent=2))
    except (OSError, ValueError, KeyError, shutil.Error, tarfile.TarError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Native SDK {args.command} failed: {error}\n")


if __name__ == "__main__":
    main()
