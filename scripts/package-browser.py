#!/usr/bin/env python3
"""Build browser SDK and standalone GNU/Linux host artifacts without publishing.

Use `check` for metadata or an existing npm archive, `notices` after a WASM build,
and `artifacts` to build both archives. Requires the pinned native inputs, Zig,
wasm32-unknown-unknown, wasm-bindgen 0.2.130, npm, GNU tar, gzip and readelf.
TERMINAL_ENGINE_GLIBC=2.28 selects cargo-zigbuild for the native binaries.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import tarfile

sys.dont_write_bytecode = True
from browser_package import BROWSER, MODULES, ROOT, checksums, notices, validate, validate_archive
from artifact_privacy import require_private


def run(*args, cwd=ROOT, capture=False, env=None):
    print("+ " + shlex.join(map(str, args)), file=sys.stderr, flush=True)
    return subprocess.run(list(map(str, args)), cwd=cwd, env=env, check=True,
                          stdout=subprocess.PIPE if capture else None, text=True).stdout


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


def artifacts(output, release_version):
    package = validate(release_version)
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
    output.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ)
    env["CARGO_TARGET_DIR"] = str(Path(env.get("CARGO_TARGET_DIR", ROOT / "target/graphics")).resolve())
    manifest = BROWSER / "host/Cargo.toml"
    # License collection needs target-specific crates too, not only those compiled here.
    for path in (BROWSER / "Cargo.toml", manifest):
        run("cargo", "fetch", "--locked", "--manifest-path", path, env=env)
    with tempfile.TemporaryDirectory(prefix=".browser-", dir=output) as temporary:
        stage = Path(temporary)
        # npm owns its tarball format and runs the build + notice prepack hook.
        run("npm", "pack", "--silent", "--ignore-scripts=false", "--pack-destination", stage,
            cwd=BROWSER, env=env)
        archives = list(stage.glob("*.tgz"))
        if len(archives) != 1:
            raise ValueError("Expected one browser npm package")
        sdk = archives[0]
        validate_archive(sdk, release_version)
        name = f"terminal-engine-browser-host-{package['version']}-{host}"
        build = ["cargo", "build"]
        if baseline:
            build = ["cargo", "zigbuild", "--target", f"{host}.{baseline}"]
            name += f"-glibc{baseline}"
        bundle = stage / name
        binaries = bundle / "bin"
        binaries.mkdir(parents=True)
        command = ["bash", str(ROOT / "scripts/native-build-env.sh"), "--cargo", str(ROOT),
                   *build, "--release", "--locked", "--manifest-path", str(manifest),
                   "--features", "bundled-assets,iroh", "--bins", "--message-format=json-render-diagnostics"]
        print("+ " + shlex.join(command), file=sys.stderr, flush=True)
        expected = {"terminal-engine-browser-host", "terminal-engine-browser-iroh"}
        with subprocess.Popen(command, cwd=ROOT, env=env, stdout=subprocess.PIPE, text=True) as process:
            for line in process.stdout:
                event = json.loads(line)
                if event["reason"] == "compiler-artifact" and event.get("executable"):
                    target = event["target"]["name"]
                    if target in expected:
                        shutil.copy2(event["executable"], binaries / target)
                        expected.remove(target)
                elif event["reason"] == "compiler-message":
                    print(event["message"].get("rendered", ""), file=sys.stderr, end="")
            if process.wait():
                raise subprocess.CalledProcessError(process.returncode, command)
        if expected:
            raise ValueError(f"Missing browser binaries: {sorted(expected)}")
        (bundle / "PLATFORM.txt").write_text(platform_info(binaries.iterdir(), host, baseline))
        notices(bundle, [(BROWSER / "Cargo.toml", "wasm32-unknown-unknown", ()), (manifest, host)])
        (bundle / "BUILD.json").write_text(json.dumps({
            "sdk": {"name": package["name"], "version": package["version"], "tarball": sdk.name},
            "target": host, "glibc_baseline": baseline or None,
            "features": ["bundled-assets", "iroh"],
            "source_commit": run("git", "rev-parse", "HEAD", capture=True).strip(),
            "source_dirty": bool(run("git", "status", "--porcelain", "--untracked-files=all", capture=True)),
        }, indent=2) + "\n")
        checksums(bundle)
        archive = stage / f"{name}.tar.gz"
        # Match the tools archive's deterministic GNU tar/gzip contract.
        with archive.open("wb") as stream:
            command = ["tar", "--sort=name", f"--mtime=@{os.environ.get('SOURCE_DATE_EPOCH', '0')}",
                       "--mode=u+rwX,go+rX,go-w", "--owner=0", "--group=0", "--numeric-owner",
                       "-C", str(stage), "-cf", "-", name]
            with subprocess.Popen(command, stdout=subprocess.PIPE) as tar:
                subprocess.run(["gzip", "-n"], stdin=tar.stdout, stdout=stream, check=True)
                tar.stdout.close()
                if tar.wait():
                    raise subprocess.CalledProcessError(tar.returncode, command)
        require_private([sdk, archive])
        sums = []
        for path in (sdk, archive):
            with path.open("rb") as stream:
                digest = hashlib.file_digest(stream, "sha256").hexdigest()
            sums.append(f"{digest}  {path.name}\n")
            shutil.move(path, output / path.name)
        checksum_path = output / f"{name}-SHA256SUMS"
        checksum_path.write_text("".join(sums))
        print(checksum_path)
        print("".join(sums), end="")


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
    args = parser.parse_args()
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
        else:
            artifacts(args.output.resolve(), args.release_version)
    except (OSError, ValueError, KeyError, tarfile.TarError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Browser package failed: {error}\n")


if __name__ == "__main__":
    main()
