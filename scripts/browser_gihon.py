"""Build, reuse or recover the browser packages with a trusted private Gihon program.

package-browser.py calls this optional path. browser_stages.py owns the producers and browser_inputs.py their inputs.
The graph compiles each WASM module and the host once, and packages them separately:

    wasm_base, wasm_webgpu -> sdk
    wasm_base -> host_binaries -> host

Only `host` records the source commit, so a new commit repeats packaging but no compilation.
Producers run in one private source tree. It contains only declared inputs and stays at one path,
because compiler flags contain that path and Cargo reuses its private target directory.
"""

import contextlib
import fcntl
import filecmp
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile

import browser_inputs as inputs
from browser_package import BROWSER
import browser_stages as stages
from gihon import Gihon
from package_files import ROOT

PROJECT = "terminal-engine-browser-packages"
WORK = ROOT / "target/gihon-browser"
STORE = WORK / "store"
TREE = WORK / "source"
WASM = "wasm32-unknown-unknown"
MANIFESTS = (BROWSER / "Cargo.toml", BROWSER / "host/Cargo.toml")
# Each product: its dependencies, its output files and its producer. Without output files, it is one archive.
PRODUCTS = {
    "wasm_base": ((), stages.WASM_FILES["base"], 'wasm base "$GIHON_OUTPUT"'),
    "wasm_webgpu": ((), stages.WASM_FILES["webgpu"], 'wasm webgpu "$GIHON_OUTPUT"'),
    "sdk": (("wasm_base", "wasm_webgpu"), (),
            'sdk "$GIHON_DEP_wasm_base" "$GIHON_DEP_wasm_webgpu" "$GIHON_OUTPUT"'),
    "host_binaries": (("wasm_base",), stages.HOST_BINARIES,
                      'host-binaries "$GIHON_DEP_wasm_base" "$GIHON_OUTPUT"'),
    "host": (("host_binaries",), (),
             'host "$GIHON_DEP_host_binaries" "$GIHON_SETTING_source_commit" "$GIHON_SETTING_source_dirty" "$GIHON_OUTPUT"'),
}
# Paths are resolved separately. Every other caller setting stays outside the producers.
INHERITED = ("HOME", "RUSTUP_TOOLCHAIN", "CARGO_BUILD_JOBS", "SOURCE_DATE_EPOCH")


def source_state():
    """Return the commit and whether the checkout differs from it."""
    def git(*arguments):
        return subprocess.check_output(["git", *arguments], cwd=ROOT, text=True).strip()
    return git("rev-parse", "HEAD"), bool(git("status", "--porcelain", "--untracked-files=all"))


def absolute(value):
    """Resolve a caller's relative path from the repository root, because producers run in another directory."""
    return (ROOT / value).resolve()


def producer_environment(baseline):
    """Return the complete environment of the tool probes and producers."""
    environment = {name: os.environ[name] for name in INHERITED if os.environ.get(name)}
    # These defaults are the ones of native-build-env.sh for the checkout.
    sources = absolute(os.environ.get("TE_NATIVE_SOURCE_DIR") or "target/sources")
    for name, default in (("CARGO_HOME", None), ("RUSTUP_HOME", None),
                          ("ZIG_GLOBAL_CACHE_DIR", ROOT / "target/zig-global-cache"),
                          ("GHOSTTY_SOURCE_ARCHIVE", sources / "ghostty.tar.gz"),
                          ("GHOSTTY_ZIG_SYSTEM_DIR", sources / "deps")):
        value = os.environ.get(name)
        if value or default and (default.exists() or name == "ZIG_GLOBAL_CACHE_DIR"):
            environment[name] = str(absolute(value or default))
    path = os.pathsep.join(str(ROOT / entry) for entry in os.environ["PATH"].split(os.pathsep))
    zig = os.environ.get("ZIG") or "zig"
    zig = shutil.which(ROOT / zig if "/" in zig else zig, path=path)
    if not zig:
        raise ValueError("Missing required tool: zig")
    programs = WORK / "bin"
    shutil.rmtree(programs, ignore_errors=True)
    programs.mkdir()
    (programs / "zig").symlink_to(Path(zig).resolve())
    (programs / "wasm-bindgen").symlink_to(ROOT / "target/wasm-bindgen-0.2.130/bin/wasm-bindgen")
    # Compiler flags contain TMPDIR. A stable directory keeps the Cargo cache usable.
    temporary = WORK / "tmp"
    shutil.rmtree(temporary, ignore_errors=True)
    temporary.mkdir()
    if baseline:
        environment["TERMINAL_ENGINE_GLIBC"] = baseline
    return {**environment, "PATH": f"{programs}{os.pathsep}{path}", "TMPDIR": str(temporary),
            "CARGO_TARGET_DIR": str(WORK / "build"), "CARGO_INCREMENTAL": "0", "CARGO_NET_OFFLINE": "true",
            "WASM_BINDGEN": "wasm-bindgen", "LC_ALL": "C", "PYTHONDONTWRITEBYTECODE": "1"}


def synchronize(tree, files, placeholders):
    """Make TREE contain exactly FILES of the checkout, and an empty file for each of the PLACEHOLDERS.

    Unchanged files keep their time, because Cargo compares it.
    """
    if tree.is_symlink():
        raise ValueError(f"The private source tree must not be a link: {tree}")
    tree.mkdir(exist_ok=True)
    expected = files | placeholders
    # This removes every link, so no later copy or producer path can leave the tree.
    for path in sorted(tree.rglob("*"), reverse=True):
        if path.is_dir() and not path.is_symlink():
            if not any(path.iterdir()):
                path.rmdir()
        elif path.is_symlink() or path.relative_to(tree).as_posix() not in expected:
            path.unlink()
    for name in files:
        source, destination = ROOT / name, tree / name
        mode = 0o755 if os.access(source, os.X_OK) else 0o644
        if not destination.exists() or not filecmp.cmp(source, destination, shallow=False):
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source, destination)
        destination.chmod(mode)
    for name in placeholders - files:
        destination = tree / name
        if not destination.exists() or destination.stat().st_size:
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(b"")


def external_settings(gihon):
    """Return the producer policy and the digests of the content outside the tree."""
    # Products share some digests. Compute them again for each comparison.
    cache = {}
    return {name: inputs.settings(name, gihon.environment, TREE, cache) for name in PRODUCTS}


def declare(gihon, target, commit, dirty):
    """Copy the declared inputs and write the graph. Return its external settings."""
    files = {name: inputs.source_files(ROOT, name) for name in PRODUCTS}
    declared = set().union(*files.values())
    # Cargo requires these unused target files to exist, but no producer reads them.
    synchronize(TREE, declared, set(inputs.placeholders(ROOT)))
    # An edit during the copy can keep the commit and the dirty flag, so compare the contents again.
    filecmp.clear_cache()
    if (source_state() != (commit, dirty)
            or any(not filecmp.cmp(ROOT / name, TREE / name, shallow=False) for name in declared)):
        raise ValueError("The source changed while it was copied. Start the command again")
    settings = external_settings(gihon)
    products = {}
    for name, (dependencies, outputs, command) in PRODUCTS.items():
        products[name] = {
            "generated": files[name], "dependencies": dependencies, "outputs": outputs,
            "tools": inputs.tools(name, target.baseline), "environment": inputs.environment(name),
            "settings": dict(settings[name]), "target": WASM if name.startswith("wasm") else target.host,
            "command": ["bash", "-c", f"exec python3 -B scripts/browser_stages.py {command}"]}
    products["host"]["settings"] |= {"source_commit": commit, "source_dirty": json.dumps(dirty)}
    gihon.config = TREE / "Gihon.toml"
    gihon.declare(products)
    return settings


def require_record(archive, target, commit, dirty):
    """Accept only a host archive of this commit, version, target and glibc baseline."""
    with tarfile.open(archive, "r:gz") as package:
        name = f"{target.name}/BUILD.json"
        if name not in package.getnames():
            raise ValueError(f"The host archive is not {target.name}")
        record = json.load(package.extractfile(name))
    expected = {"source_commit": commit, "target": target.host, "glibc_baseline": target.baseline or None}
    if dirty is not None:
        expected["source_dirty"] = dirty
    wrong = [name for name, value in expected.items() if record[name] != value]
    wrong += [f"sdk {name}" for name in ("name", "version") if record["sdk"][name] != target.package[name]]
    if wrong:
        raise ValueError(f"The host archive does not belong to this source and request: {', '.join(wrong)}")


def require_fresh(output):
    if os.path.lexists(output) and (not output.is_dir() or any(output.iterdir())):
        raise ValueError(f"Select a new or empty output directory: {output}")


def deliver(gihon, pin, target, output, release_version, commit, dirty):
    """Extract both packages by their pin and publish them through the checks of every browser build.

    The complete directory appears in one step. If another command filled the output first, this fails.
    """
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=f".{output.name}.", dir=output.parent) as temporary:
        packages = {name: Path(temporary, name) for name in ("sdk", "host")}
        for name, path in packages.items():
            gihon.recover(pin, name, path)
            path.chmod(0o644)
        require_record(packages["host"], target, commit, dirty)
        checksums = stages.finish(packages["sdk"], packages["host"], Path(temporary, "packages"), release_version)
        checksums.parent.rename(output)
        return checksums.name


@contextlib.contextmanager
def private_tree():
    """Serialize the users of the source tree, its Cargo target directory and its temporary files.

    Producers inherit the lock, so it also covers producers that outlive a killed command.
    """
    with (WORK / "lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        yield lock.fileno()


def package(output, release_version, options):
    """Run one request and return its report. OPTIONS holds the --gihon values of package-browser.py."""
    target = stages.preflight(release_version)
    if not options.gihon_plan:
        require_fresh(output)
    commit, dirty = source_state()
    WORK.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="run-", dir=WORK) as temporary:
        def connect(environment=None):
            return Gihon(PROJECT, options.gihon, options.gihon_sha256, options.gihon_store or STORE,
                         Path(temporary), environment)
        if options.gihon_recover:
            # Nothing compares the inputs here. A release needs a clean record of exactly this clean commit.
            if release_version and dirty:
                raise ValueError("Recovery of a release needs a clean source checkout")
            checksums = deliver(connect(), options.gihon_recover, target, output, release_version, commit,
                                False if release_version else None)
            return {"manifest": options.gihon_recover, "checksums": checksums}
        with private_tree() as lock:
            # The notices need the registry sources. Producers then work offline.
            for manifest in MANIFESTS:
                stages.run("cargo", "fetch", "--locked", "--manifest-path", manifest)
            gihon = connect(producer_environment(target.baseline))
            gihon.pass_fds = (lock,)
            settings = declare(gihon, target, commit, dirty)
            if options.gihon_plan:
                return gihon.plan(options.gihon_base, options.gihon_prior_inventory)
            build = gihon.build(options.gihon_base, options.gihon_resume, checkpoint_log=options.gihon_checkpoint_log)
            if settings != external_settings(gihon):
                raise ValueError("Dependency sources or build settings changed during the build")
            checksums = deliver(gihon, build["digest"], target, output, release_version, commit, dirty)
            if options.gihon_inventory:
                gihon.inventory(options.gihon_inventory)
        return {"manifest": build["digest"], "built": build["built"], "diagnostics": build["diagnostics"],
                "checksums": checksums}
