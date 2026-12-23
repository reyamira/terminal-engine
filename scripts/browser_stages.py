#!/usr/bin/env python3
"""Reusable browser producers for direct builds and opt-in staged execution."""

import argparse
from dataclasses import dataclass
import filecmp
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib

sys.dont_write_bytecode = True
from artifact_privacy import require_private
from browser_package import BROWSER, MODULES, notices, validate, validate_archive
from package_files import ROOT, checksums

WASM_FILES = {
    variant: tuple(stem + suffix for suffix in (".js", ".d.ts", "_bg.wasm", "_bg.wasm.d.ts"))
    for variant, stem in (("base", "terminal_engine_wasm"), ("webgpu", "terminal_engine_webgpu"))
}
MODULE_PATHS = {"base": "example/pkg/", "webgpu": "example/pkg-webgpu/"}
HOST_BINARIES = ("terminal-engine-browser-host", "terminal-engine-browser-iroh")


@dataclass(frozen=True)
class BuildContext:
    package: dict
    host: str
    baseline: str
    env: dict

    @property
    def name(self):
        return host_name(self)


def run(*args, cwd=ROOT, capture=False, env=None):
    print("+ " + shlex.join(map(str, args)), file=sys.stderr, flush=True)
    return subprocess.run(list(map(str, args)), cwd=cwd, env=env, check=True, text=True,
                          stdout=subprocess.PIPE if capture else sys.stderr).stdout


def cargo_manifests(root, entry):
    """Return ENTRY and the manifests of its path dependencies. Cargo reads the optional and unused ones too."""
    pending, found = [entry], set()
    while pending:
        name = pending.pop()
        if name in found:
            continue
        found.add(name)
        manifest = root / name
        data = tomllib.loads(manifest.read_text())
        for replacements in (data.get("replace", {}), *data.get("patch", {}).values()):
            if any(isinstance(value, dict) and "path" in value for value in replacements.values()):
                raise ValueError("Optional browser reuse does not support Cargo path patches or replacements")
        for table in (data, *data.get("target", {}).values()):
            for section in ("dependencies", "dev-dependencies", "build-dependencies"):
                for dependency in table.get(section, {}).values():
                    if isinstance(dependency, dict) and "path" in dependency:
                        path = (manifest.parent / dependency["path"] / "Cargo.toml").resolve()
                        pending.append(path.relative_to(root).as_posix())
    return found


def add_unused_cargo_targets():
    """Add an empty file for each Cargo target that a private input tree omits.

    Cargo refuses a manifest without its target files, even if nothing builds them. The names come only from the
    manifests, which are declared inputs. A complete checkout has all these files, so nothing changes there.
    """
    manifests = set()
    for entry in ("crates/wasm/Cargo.toml", "crates/wasm/host/Cargo.toml"):
        if (ROOT / entry).is_file():
            manifests |= cargo_manifests(ROOT, entry)
    for name in manifests:
        package = (ROOT / name).parent
        data = tomllib.loads((ROOT / name).read_text())
        # Every package here is a library or has one. Each entry lists the paths that satisfy Cargo.
        targets = [[data.get("lib", {}).get("path", "src/lib.rs")]]
        for kind, directory in (("bin", "src/bin"), ("example", "examples"), ("test", "tests"), ("bench", "benches")):
            for target in data.get(kind, ()):
                stem = f"{directory}/{target['name']}"
                targets.append([target["path"]] if "path" in target else [f"{stem}.rs", f"{stem}/main.rs"])
        program = data["package"].get("default-run")
        if program and all(target["name"] != program for target in data.get("bin", ())):
            default = ["src/main.rs"] if program == data["package"]["name"] else []
            targets.append([*default, f"src/bin/{program}.rs", f"src/bin/{program}/main.rs"])
        build = data["package"].get("build")
        if isinstance(build, str) or "links" in data["package"]:
            targets.append([build if isinstance(build, str) else "build.rs"])
        for paths in targets:
            if not any((package / path).is_file() for path in paths):
                (package / paths[0]).parent.mkdir(parents=True, exist_ok=True)
                (package / paths[0]).touch(exist_ok=False)


def build_environment():
    host = next(line.removeprefix("host: ") for line in run("rustc", "-vV", capture=True).splitlines()
                if line.startswith("host: "))
    if not host.endswith("-linux-gnu"):
        raise ValueError(f"Browser host artifacts require GNU/Linux, got {host}")
    if os.environ.get("CARGO_BUILD_TARGET", host) != host:
        raise ValueError("Build browser host artifacts without a foreign CARGO_BUILD_TARGET")
    if "DOCS_RS" in os.environ or os.environ.get("GHOSTTY_SOURCE_DIR"):
        raise ValueError("Unset DOCS_RS and GHOSTTY_SOURCE_DIR; artifacts need pinned native inputs")
    baseline = os.environ.get("TERMINAL_ENGINE_GLIBC", "")
    if baseline and not re.fullmatch(r"2\.[0-9]+", baseline):
        raise ValueError("TERMINAL_ENGINE_GLIBC must be 2.MINOR")
    env = dict(os.environ)
    env["CARGO_TARGET_DIR"] = str(Path(env.get("CARGO_TARGET_DIR", ROOT / "target/graphics")).resolve())
    return host, baseline, env


def preflight(release_version=None):
    return BuildContext(validate(release_version), *build_environment())


def sdk_name(package):
    return f"{package['name'].lstrip('@').replace('/', '-')}-{package['version']}.tgz"


def host_name(context):
    name = f"terminal-engine-browser-host-{context.package['version']}-{context.host}"
    return name + (f"-glibc{context.baseline}" if context.baseline else "")


def copy_changed(source, destination):
    """Keep Cargo's include_bytes! inputs fresh only when their bytes change."""
    if destination.is_file() and filecmp.cmp(source, destination, shallow=False):
        return
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, destination)


def place_module(source, variant, destination):
    for name in WASM_FILES[variant]:
        copy_changed(source / name, destination / name)


def build_wasm(variant, out_dir):
    out_dir.mkdir(parents=True, exist_ok=True)
    run("bash", BROWSER / "build.sh", f"--{variant}", "--output", out_dir)
    if {path.name for path in out_dir.iterdir()} != set(WASM_FILES[variant]):
        raise ValueError(f"Unexpected {variant} WASM producer output")


def pack_sdk(base_dir, webgpu_dir, out_file):
    package = validate()
    out_file.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".sdk-", dir=out_file.parent) as temporary:
        stage = Path(temporary)
        workspace = stage / "package"
        workspace.mkdir()
        shutil.copyfile(BROWSER / "package.json", workspace / "package.json")
        for pattern in package["files"]:
            if any(pattern.startswith(module) for module in MODULES):
                continue
            for source in BROWSER.glob(pattern):
                destination = workspace / source.relative_to(BROWSER)
                destination.parent.mkdir(parents=True, exist_ok=True)
                # npm records the executable bit, for example of subset-fonts.py.
                shutil.copy(source, destination)
        for source in BROWSER.iterdir():
            if (source.is_file()
                    and source.name.lower().split(".", 1)[0] in ("readme", "license", "licence", "copying")):
                shutil.copyfile(source, workspace / source.name)
        for variant, source in (("base", base_dir), ("webgpu", webgpu_dir)):
            module = MODULE_PATHS[variant]
            destination = workspace / module
            place_module(source, variant, destination)
            notices(destination, [(BROWSER / "Cargo.toml", "wasm32-unknown-unknown", MODULES[module])])
            checksums(destination)
        run("npm", "pack", "--silent", "--ignore-scripts", "--pack-destination", stage, cwd=workspace)
        archive = stage / sdk_name(package)
        validate_archive(archive)
        shutil.move(archive, out_file)
    return out_file


def build_host(base_dir, out_dir):
    host, baseline, env = build_environment()
    place_module(base_dir, "base", BROWSER / "example/pkg")
    out_dir.mkdir(parents=True, exist_ok=True)
    build = ["cargo", "build"]
    if baseline:
        build = ["cargo", "zigbuild", "--target", f"{host}.{baseline}"]
    command = ["bash", str(ROOT / "scripts/native-build-env.sh"), "--cargo", str(ROOT),
               *build, "--release", "--locked", "--manifest-path", str(BROWSER / "host/Cargo.toml"),
               "--features", "bundled-assets,iroh", "--bins", "--message-format=json-render-diagnostics"]
    print("+ " + shlex.join(command), file=sys.stderr, flush=True)
    expected = set(HOST_BINARIES)
    with subprocess.Popen(command, cwd=ROOT, env=env, stdout=subprocess.PIPE, text=True) as process:
        for line in process.stdout:
            event = json.loads(line)
            if event["reason"] == "compiler-artifact" and event.get("executable"):
                target = event["target"]["name"]
                if target in expected:
                    shutil.copyfile(event["executable"], out_dir / target)
                    (out_dir / target).chmod(0o755)
                    expected.remove(target)
            elif event["reason"] == "compiler-message":
                print(event["message"].get("rendered", ""), file=sys.stderr, end="")
        if process.wait():
            raise subprocess.CalledProcessError(process.returncode, command)
    if expected:
        raise ValueError(f"Missing browser binaries: {sorted(expected)}")


def platform_info(binaries, host, baseline):
    lines = [f"Target: {host}\n", run("rustc", "--version", capture=True)]
    for binary in sorted(binaries):
        header = run("readelf", "-hW", binary, capture=True)
        dynamic = run("readelf", "-dW", binary, capture=True)
        versions = run("readelf", "-VW", binary, capture=True)
        if re.search(r"\((?:RPATH|RUNPATH)\)", dynamic):
            raise ValueError(f"Unexpected runtime search path in {binary.name}")
        required = sorted({tuple(map(int, match.split(".")))
                           for match in re.findall(r"GLIBC_([0-9.]+)", versions)})
        if baseline and required and required[-1] > tuple(map(int, baseline.split("."))):
            raise ValueError(f"{binary.name} needs glibc {'.'.join(map(str, required[-1]))}, newer than {baseline}")
        lines.extend([f"\n{binary.name}\n", "\n".join(line for line in header.splitlines()
                      if "Class:" in line or "Machine:" in line) + "\n",
                      "\n".join(line for line in dynamic.splitlines() if "(NEEDED)" in line) + "\n",
                      f"Highest referenced glibc: {'.'.join(map(str, required[-1])) if required else 'none'}\n"])
    return "".join(lines)


def pack_host(binaries_dir, out_file, commit, dirty):
    context = preflight()
    out_file.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".host-", dir=out_file.parent) as temporary:
        stage = Path(temporary)
        name = host_name(context)
        bundle = stage / name
        binaries = bundle / "bin"
        binaries.mkdir(parents=True)
        for binary in HOST_BINARIES:
            shutil.copyfile(binaries_dir / binary, binaries / binary)
            (binaries / binary).chmod(0o755)
        (bundle / "PLATFORM.txt").write_text(platform_info(binaries.iterdir(), context.host, context.baseline))
        notices(bundle, [(BROWSER / "Cargo.toml", "wasm32-unknown-unknown", ()),
                         (BROWSER / "host/Cargo.toml", context.host)])
        (bundle / "BUILD.json").write_text(json.dumps({
            "sdk": {"name": context.package["name"], "version": context.package["version"],
                    "tarball": sdk_name(context.package)},
            "target": context.host, "glibc_baseline": context.baseline or None,
            "features": ["bundled-assets", "iroh"],
            "source_commit": commit, "source_dirty": dirty,
        }, indent=2) + "\n")
        checksums(bundle)
        with out_file.open("wb") as stream:
            command = ["tar", "--sort=name", f"--mtime=@{os.environ.get('SOURCE_DATE_EPOCH', '0')}",
                       "--mode=u+rwX,go+rX,go-w", "--owner=0", "--group=0", "--numeric-owner",
                       "-C", str(stage), "-cf", "-", name]
            with subprocess.Popen(command, stdout=subprocess.PIPE) as tar:
                subprocess.run(["gzip", "-n"], stdin=tar.stdout, stdout=stream, check=True)
                tar.stdout.close()
                if tar.wait():
                    raise subprocess.CalledProcessError(tar.returncode, command)
    return out_file


def finish(sdk_file, host_file, output, release_version=None):
    context = preflight(release_version)
    output.mkdir(parents=True, exist_ok=True)
    # Keep in-place publishers together without leaving a lock file in the bundle.
    descriptor = os.open(output, os.O_RDONLY | os.O_DIRECTORY)
    try:
        fcntl.flock(descriptor, fcntl.LOCK_EX)
        validate_archive(sdk_file, release_version)
        require_private([sdk_file, host_file])
        sums = []
        for source, name in ((sdk_file, sdk_name(context.package)), (host_file, host_name(context) + ".tar.gz")):
            with source.open("rb") as stream:
                digest = hashlib.file_digest(stream, "sha256").hexdigest()
            sums.append(f"{digest}  {name}\n")
            destination = output / name
            if source.resolve() != destination.resolve():
                shutil.move(source, destination)
        checksum_path = output / f"{host_name(context)}-SHA256SUMS"
        with tempfile.TemporaryDirectory(prefix=".browser-publish-", dir=output) as temporary:
            staged = Path(temporary) / "SHA256SUMS"
            staged.write_text("".join(sums))
            staged.replace(checksum_path)
        return checksum_path
    finally:
        os.close(descriptor)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    wasm = commands.add_parser("wasm")
    wasm.add_argument("variant", choices=WASM_FILES)
    wasm.add_argument("output", type=Path)
    sdk = commands.add_parser("sdk")
    sdk.add_argument("base", type=Path)
    sdk.add_argument("webgpu", type=Path)
    sdk.add_argument("output", type=Path)
    binaries = commands.add_parser("host-binaries")
    binaries.add_argument("base", type=Path)
    binaries.add_argument("output", type=Path)
    host = commands.add_parser("host")
    host.add_argument("binaries", type=Path)
    host.add_argument("commit")
    host.add_argument("dirty", choices=("true", "false"))
    host.add_argument("output", type=Path)
    args = parser.parse_args()
    try:
        add_unused_cargo_targets()
        if args.command == "wasm":
            build_wasm(args.variant, args.output.resolve())
        elif args.command == "sdk":
            pack_sdk(args.base.resolve(), args.webgpu.resolve(), args.output.resolve())
        elif args.command == "host-binaries":
            build_host(args.base.resolve(), args.output.resolve())
        else:
            pack_host(args.binaries.resolve(), args.output.resolve(), args.commit, args.dirty == "true")
    except (OSError, ValueError, KeyError, tarfile.TarError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Browser stage failed: {error}\n")


if __name__ == "__main__":
    main()
