"""Browser products and entrypoints for the repository's shared Gihon plan.

This module declares producers. ci_graph owns scheduling, trusted reuse and recovery.
"""

import contextlib
import json
import re
import shlex
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import tomllib

import browser_inputs as inputs
from browser_package import (BROWSER, HOST_BINARIES, MODULE_PATHS, MODULES, WASM_FILES, sdk_name,
                             validate_archive)
from browser_compile import place_module
from cargo_inputs import empty_files
from package_files import ROOT
from products import Context

WORK = ROOT / "target/gihon-ci"
STORE = WORK / "store"
WASM = "wasm32-unknown-unknown"
HOST = "x86_64-unknown-linux-gnu"
PRODUCTS = {
    "metadata": ((), (), 'metadata "$GIHON_OUTPUT"'),
    "wasm_base": ((), WASM_FILES["base"], 'wasm base "$GIHON_OUTPUT"'),
    "wasm_webgpu": ((), WASM_FILES["webgpu"], 'wasm webgpu "$GIHON_OUTPUT"'),
    "sdk": (("wasm_base", "wasm_webgpu"), (),
            'sdk "$GIHON_DEP_browser_wasm_base" "$GIHON_DEP_browser_wasm_webgpu" "$GIHON_OUTPUT"'),
    "host_binaries": (("wasm_base",), HOST_BINARIES,
                      'host-binaries "$GIHON_DEP_browser_wasm_base" "$GIHON_OUTPUT"'),
    "host": (("host_binaries",), (),
             'host "$GIHON_DEP_browser_host_binaries" "$GIHON_COMMIT" '
             '"$(python3 -B scripts/browser_inputs.py --dirty)" "$GIHON_OUTPUT"'),
    "archives": (("sdk", "host"), (),
                 'archives "$GIHON_DEP_browser_sdk" "$GIHON_DEP_browser_host" "$GIHON_COMMIT" '
                 '"$(python3 -B scripts/browser_inputs.py --dirty)" "$GIHON_OUTPUT"'),
}


def declarations(files, context):
    """Declare the same recipes on every host, without running a tool probe."""
    if context.glibc and not re.fullmatch(r"2\.[0-9]+", context.glibc):
        raise ValueError("TERMINAL_ENGINE_GLIBC must be 2.MINOR")
    release_version = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]["version"] if context.release else None
    package = json.loads((BROWSER / "package.json").read_text())
    suffix = f"-glibc{context.glibc}" if context.glibc else ""
    host_name = f"terminal-engine-browser-host-{package['version']}-{HOST}{suffix}"
    products = {}
    for name, (dependencies, outputs, command) in PRODUCTS.items():
        selected = inputs.source_files(ROOT, name, files)
        if release_version and name in ("metadata", "archives"):
            command += " --release-version " + shlex.quote(release_version)
        if name == "archives":
            outputs = (sdk_name(package), host_name + ".tar.gz", host_name + "-SHA256SUMS")
        producer = "browser_compile.py" if name in inputs.COMPILE else "browser_stages.py"
        products["browser_" + name] = {
            "generated": selected, "isolated": True, "empty_files": empty_files(ROOT, selected),
            "dependencies": ["browser_" + dependency for dependency in dependencies], "outputs": outputs,
            "requires": ["linux-x64"] if name in ("host_binaries", "host", "archives") else [],
            "target": WASM if name in ("metadata", "wasm_base", "wasm_webgpu", "sdk") else HOST,
            "tools": inputs.tools(name, context.glibc), "environment": inputs.environment(name),
            "settings": {"glibc": context.glibc if name in ("host_binaries", "host", "archives") else "",
                         "release_version": (release_version or "") if name in ("metadata", "archives") else ""},
            "command": ["bash", "-c", f'CARGO_TARGET_DIR="${{CARGO_TARGET_DIR:-$PWD/target/build}}/browser_{name}" '
                        f'TERMINAL_ENGINE_GLIBC={shlex.quote(context.glibc)} '
                        f"exec python3 -B scripts/{producer} {command}"]}
    for name in ("host", "archives"):
        products["browser_" + name]["commit_bound"] = True
    return products


def source_state():
    def git(*arguments):
        return subprocess.check_output(["git", *arguments], cwd=ROOT, text=True).strip()
    return git("rev-parse", "HEAD"), bool(git("status", "--porcelain", "--untracked-files=all"))


def require_fresh(output):
    if os.path.lexists(output) and (not output.is_dir() or any(output.iterdir())):
        raise ValueError(f"Select a new or empty output directory: {output}")


@contextlib.contextmanager
def tool_path():
    """Keep the existing checkout-local bindgen installation usable for npm and release commands."""
    original = os.environ["PATH"]
    previous_target = os.environ.get("CARGO_TARGET_DIR")
    os.environ["CARGO_TARGET_DIR"] = str(Path(previous_target or WORK / "browser-build").resolve())
    bindgen = ROOT / "target/wasm-bindgen-0.2.130/bin"
    path = os.pathsep.join(str(ROOT / entry) for entry in original.split(os.pathsep))
    os.environ["PATH"] = str(bindgen) + os.pathsep + path
    try:
        yield
    finally:
        os.environ["PATH"] = original
        if previous_target is None:
            os.environ.pop("CARGO_TARGET_DIR", None)
        else:
            os.environ["CARGO_TARGET_DIR"] = previous_target


def execute(products, context, options):
    """Use the shared runner for normal builds and all explicit build/recovery controls."""
    import ci_graph
    if not options.gihon_plan:
        inputs.prepare(("wasm", "host") if "browser_archives" in products else ("wasm",))
    return ci_graph.run_local(products, context=context, program=options.gihon, digest=options.gihon_sha256,
                              store=options.gihon_store, base=options.gihon_base, resume=options.gihon_resume,
                              checkpoint_log=options.gihon_checkpoint_log, inventory=options.gihon_inventory,
                              prior_inventory=options.gihon_prior_inventory, explain=options.gihon_plan)


def recover(pin, products, output, options):
    import ci_graph
    return ci_graph.recover(pin, products, output, program=options.gihon, digest=options.gihon_sha256,
                            store=options.gihon_store)


def package(output, release_version, options):
    """Build or recover the checked archives, then deliver them as one directory."""
    import browser_stages as stages

    context = Context(glibc=os.environ.get("TERMINAL_ENGINE_GLIBC", ""), release=bool(release_version))
    if options.gihon_plan:
        with tool_path():
            return execute(("browser_archives",), context, options)
    target = stages.preflight(release_version)
    commit, dirty = source_state()
    require_fresh(output)
    if options.gihon_recover and release_version and dirty:
        raise ValueError("Recovery of a release needs a clean source checkout")
    with tool_path():
        if options.gihon_recover:
            result = {"digest": options.gihon_recover}
        else:
            result = execute(("browser_archives",), context, options)
        output.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix=f".{output.name}.", dir=output.parent) as temporary:
            recovered = Path(temporary, "recovered")
            recover(result["digest"], ("browser_archives",), recovered, options)
            archives = recovered / "browser_archives"
            sdk = archives / sdk_name(target.package)
            host = archives / (target.name + ".tar.gz")
            expected_dirty = (False if release_version else None) if options.gihon_recover else dirty
            stages.require_record(host, target, commit, expected_dirty)
            # Recheck privacy and packed contents even when the receipt came from a trusted older build.
            checksum_file = stages.finish(sdk, host, archives, release_version)
            if source_state() != (commit, dirty):
                raise ValueError("The source changed during the build. Start the command again")
            if output.exists():
                output.rmdir()
            archives.rename(output)
    return {"manifest": result["digest"], "built": result.get("built", []),
            "diagnostics": result.get("diagnostics", {}), "checksums": checksum_file.name}


def npm(command, options):
    """Build modules or prepare npm's generated payload without calling npm lifecycle scripts."""
    import browser_stages as stages

    selected = ("browser_wasm_base", "browser_wasm_webgpu") if command == "build" else ("browser_sdk",)
    with tool_path():
        result = ({"digest": options.gihon_recover} if options.gihon_recover
                  else execute(selected, Context(glibc=""), options))
        if options.gihon_plan:
            return result
        with tempfile.TemporaryDirectory(prefix="terminal-engine-npm-") as temporary:
            recovered = Path(temporary, "recovered")
            recover(result["digest"], selected, recovered, options)
            if command == "build":
                for variant in ("base", "webgpu"):
                    place_module(recovered / ("browser_wasm_" + variant), variant,
                                 BROWSER / MODULE_PATHS[variant])
            else:
                sdk = recovered / "browser_sdk"
                validate_archive(sdk)
                from artifact_privacy import require_private
                require_private([sdk])
                with tarfile.open(sdk, "r:gz") as archive:
                    archive.extractall(Path(temporary, "unpacked"), filter="data")
                for module in MODULES:
                    source = Path(temporary, "unpacked/package", module)
                    destination = BROWSER / module
                    if destination.exists():
                        shutil.rmtree(destination)
                    shutil.copytree(source, destination)
    return {"manifest": result["digest"], "built": result.get("built", [])}
