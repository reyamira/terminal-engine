#!/usr/bin/env python3
"""Build, check and recover the seven native SDK packages with Gihon.

`plan` explains which products would be built, without running a producer.
`build` compiles the engine if necessary and makes the packages, without the client checks.
`check` also compiles and runs the clients of the seven SDKs. With --full it runs every check, replays earlier
releases and saves the clients as a private baseline; without it, only the SDKs that TE_SDK_PRODUCTS selects.
`recover` extracts packages that an earlier build made. It needs no source or producer tool.
`export` and `receive` move the packages of one manifest to another store. With --completed they move finished work:
only public build products, or everything with --private.

gihon_native_inputs.py declares the products and native_stages.py produces them. Gihon schedules them, runs each one
in a private tree of its declared inputs, and reuses it while its inputs, tools and dependencies stay the same.
The pins of this store's own builds are in pins.json beside the store. A later command reuses their finished products,
also after a failure. Send a transfer pin separately from its file. A pin selects exact bytes; it approves no release.
"""

import argparse
import contextlib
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
from products import CLIENTS

PROJECT = "terminal-engine-native-sdk"
STORE = ROOT / "target/gihon-native/store"
TOOLCHAIN = ROOT / "target/native-language-toolchain"
# Most checks wait for processes and terminals, not for a CPU. Cargo has its own limit, CARGO_BUILD_JOBS.
JOBS = 8
# Every other caller setting stays outside the producers. The ones that can change a product are in its identity.
INHERITED = (
    "HOME", "RUSTUP_TOOLCHAIN", "CARGO_BUILD_JOBS", "CARGO_PROFILE_RELEASE_OPT_LEVEL", "CC", "CXX",
    "GO_LICENSE_FILE", "LIBGHOSTTY_VT_SYS_CPU", "LIBGHOSTTY_VT_SYS_OPTIMIZE", "NODE_INCLUDE_DIR",
    "TE_CI_KOTLIN_SINGLE", "TE_CI_LLD", "TE_CI_SWIFT_ONONE", "TE_CI_VT_MANIFEST_SHA256", "TE_SDK_SWIFT_RUNTIME_PATH",
    "npm_config_offline")
BASELINES = {"saved": "TE_SDK_BASELINE", "first": "TE_SDK_BASELINE_FIRST", "latest": "TE_SDK_BASELINE_LATEST"}
# Public recovery holds only build products of public sources. Receipts and captured clients stay private.
PUBLIC_PRODUCTS = frozenset({
    "compiled", "compatibility", "fixtures", "kotlin_classes", "node_dependencies", "typescript_compiled",
    *(f"payload_{language}" for language in CLIENTS)})


def selected_languages():
    value = os.environ.get("TE_SDK_PRODUCTS", "all")
    languages = tuple(CLIENTS) if value == "all" else tuple(value.split(","))
    if not languages or len(set(languages)) != len(languages) or not set(languages) <= set(CLIENTS):
        raise ValueError("TE_SDK_PRODUCTS must be all or distinct comma-separated SDK names")
    return languages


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
    environment["RUSTUP_AUTO_INSTALL"] = "0"
    if os.environ.get("GHOSTTY_SOURCE_DIR"):
        raise ValueError("Unset GHOSTTY_SOURCE_DIR; the packages need the pinned native sources")
    imported_vt = os.environ.get("TE_CI_VT")
    # These defaults are the ones of native-build-env.sh for the checkout.
    sources = absolute(os.environ.get("TE_NATIVE_SOURCE_DIR") or "target/sources")
    paths = {
        "CARGO_HOME": None, "RUSTUP_HOME": None, "TE_CI_VT": None, "NODE_INCLUDE_DIR": None,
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
                                        env={**environment, "PATH": path}, timeout=10).strip(), "bin")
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
    # The archives beside the packages are only the cache of `zig build --fetch`.
    return cargo_inputs.tree_digest(directory, skip=lambda name: "/" not in name and name.endswith(".tar.gz"))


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
        elif name == "node_headers":
            import node_headers
            settings[name] = node_headers.digest(environment)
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
    """Return the products to declare, so one SDK check needs no tools, new files or external inputs of the others.

    Gihon still selects, orders and reuses the products of the declared graph itself.
    """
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
                                       flag("TE_SDK_BASELINE_BOOTSTRAP"), "TE_CI_VT" in environment,
                                       languages=selected_languages(), stress=flag("TE_SDK_STRESS"))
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


def name_packages(recovered, languages, directory):
    """Give the recovered packages their file names and check them. With the C package, all must have its record."""
    directory.mkdir()
    packages, record = {}, None
    for language in sorted(languages, key=lambda language: language != "c"):
        name, own_record, validate = distributions.package_format(language)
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


def deliver(gihon, build, output, languages=CLIENTS, full=True):
    """Publish the selected packages and reports. Only a full gate captures private baseline clients."""
    pin = build["digest"]
    with published(output) as (directory, work):
        recovered = work / "recovered"
        gihon.recover(pin, (*languages, "reports", *(("baseline",) if full else ())), recovered)
        directory.mkdir()
        packages = name_packages(recovered, languages, directory / "packages")
        for product, names in (("reports", inputs.REPORTS), *((
                ("baseline", inputs.BASELINE),) if full else ())):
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


def send_completed(gihon, output, private=False):
    """Export the finished work of the newest build for another run of the same checks.

    Private transfers hold everything, also after a failure; keep them out of public storage. A public transfer holds
    only the allowlisted build products of a completely passed build that every commit can reuse. Their bytes are
    checked for private content first.
    """
    empty = {"transfer": None, "products": []}
    builds = gihon_history.pins(history(gihon.store))
    if not builds:
        return empty
    pin = builds[0]
    manifest = gihon.store / "manifests" / f"{pin}.json"
    failed = not manifest.is_file()
    if failed and not private:
        return empty  # Products of a failed gate did not all pass their checks.
    record = gihon.store / "checkpoints" / f"{pin}.json" if failed else manifest
    artifacts = json.loads(record.read_text())["artifacts"]
    if private:
        products = sorted(artifacts)
    else:
        def bound(name):
            artifact = artifacts[name]
            return "commit" in artifact["fingerprint"] or any(map(bound, artifact["dependencies"]))

        def public(name):
            return name in PUBLIC_PRODUCTS and all(map(public, artifacts[name]["dependencies"]))

        products = sorted(name for name in artifacts if public(name) and not bound(name))
    if not products:
        return empty
    if private:
        transfer = gihon.export(pin, products, output, checkpoint=failed)
    else:
        with tempfile.TemporaryDirectory(prefix=f".{output.name}.", dir=output.parent) as temporary:
            recovered, bundle, metadata = (Path(temporary, name) for name in ("products", "bundle", "manifest.txt"))
            gihon.recover(pin, products, recovered)
            transfer = gihon.export(pin, products, bundle)
            metadata.write_text(json.dumps(transfer["manifest"]))
            require_private([metadata, recovered])
            os.link(bundle, output)
    return {"transfer": transfer["digest"], "products": products}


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
        if name == "check":
            command.add_argument("--full", action="store_true", default=flag("TE_SDK_FULL"),
                                 help="run the full gate and capture its private upgrade baseline")
        if name in ("export", "receive"):
            command.add_argument("--completed", action="store_true",
                                 help="move all finished work instead of checked packages")
            command.add_argument("--private", action="store_true",
                                 help="allow exact private checkpoint state; never put this transfer in public storage")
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
    if getattr(args, "private", False) and not args.completed:
        parser.error("--private requires --completed")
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
        selected = (("baseline" if args.full else "routine"),) if whole else tuple(args.product or CLIENTS)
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
                return deliver(gihon, build, args.output, CLIENTS if args.full else selected_languages(), args.full)
            result = {"manifest": build["digest"], "built": build["built"], "diagnostics": build["diagnostics"]}
            if args.command == "build":
                result["packages"] = extract(gihon, build["digest"], selected, args.output)
            return result
    gihon = Gihon(PROJECT, args.gihon, args.gihon_sha256, args.store, work)
    if getattr(args, "private", False):
        gihon.commit = source_state()[0]  # Private state includes products that name this commit.
    languages = tuple(language for language in CLIENTS if not args.product or language in args.product)
    if args.command == "recover":
        return {"manifest": args.manifest, "packages": extract(gihon, args.manifest, languages, args.output)}
    if args.command == "export":
        if args.completed:
            return send_completed(gihon, args.output.absolute(), args.private)
        transfer, packages = send(gihon, args.manifest, languages, args.output.absolute())
        return {"manifest": args.manifest, "transfer": transfer, "packages": packages}
    if args.completed:
        if not args.private and not set(args.product) <= PUBLIC_PRODUCTS:
            raise ValueError("Public recovery cannot receive clients, checks or baseline products")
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
