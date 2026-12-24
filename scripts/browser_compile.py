#!/usr/bin/env python3
"""Compile browser modules and bundled hosts, independent of archive packaging."""

import argparse
import filecmp
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys

sys.dont_write_bytecode = True
ROOT = Path(__file__).resolve().parents[1]
BROWSER = ROOT / "crates/wasm"
WASM_FILES = {
    variant: tuple(stem + suffix for suffix in (".js", ".d.ts", "_bg.wasm", "_bg.wasm.d.ts"))
    for variant, stem in (("base", "terminal_engine_wasm"), ("webgpu", "terminal_engine_webgpu"))
}
HOST_BINARIES = ("terminal-engine-browser-host", "terminal-engine-browser-iroh")


def run(*args, cwd=ROOT, capture=False, env=None):
    print("+ " + shlex.join(map(str, args)), file=sys.stderr, flush=True)
    return subprocess.run(list(map(str, args)), cwd=cwd, env=env, check=True, text=True,
                          stdout=subprocess.PIPE if capture else sys.stderr).stdout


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


def copy_changed(source, destination):
    """Keep Cargo's include_bytes! inputs fresh only when their bytes change."""
    destination.parent.mkdir(parents=True, exist_ok=True)
    if destination.is_file() and filecmp.cmp(source, destination, shallow=False):
        return
    shutil.copyfile(source, destination)


def place_module(source, variant, destination):
    for name in WASM_FILES[variant]:
        copy_changed(source / name, destination / name)


def build_wasm(variant, out_dir):
    out_dir.mkdir(parents=True, exist_ok=True)
    run("bash", BROWSER / "build.sh", f"--{variant}", "--output", out_dir)
    if {path.name for path in out_dir.iterdir()} != set(WASM_FILES[variant]):
        raise ValueError(f"Unexpected {variant} WASM producer output")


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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    wasm = commands.add_parser("wasm")
    wasm.add_argument("variant", choices=WASM_FILES)
    wasm.add_argument("output", type=Path)
    host = commands.add_parser("host-binaries")
    host.add_argument("base", type=Path)
    host.add_argument("output", type=Path)
    args = parser.parse_args()
    from browser_inputs import producer_environment
    environment = producer_environment(os.environ)
    os.environ.clear()
    os.environ.update(environment)
    try:
        if args.command == "wasm":
            build_wasm(args.variant, args.output.resolve())
        else:
            build_host(args.base.resolve(), args.output.resolve())
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Browser compilation failed: {error}\n")


if __name__ == "__main__":
    main()
