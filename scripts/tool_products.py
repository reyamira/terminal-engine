#!/usr/bin/env python3
"""Contribute host tools and independent consumers to the repository's Gihon graph."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import tomllib

import build_identity
from cargo_inputs import empty_files
from gihon import add_arguments
from products import Context, definition
from release_checks import LIBRARIES, source_files, workspace_files
from tool_compile import BINARIES

ROOT = Path(__file__).resolve().parents[1]
HOSTS = {
    "linux-x64": "x86_64-unknown-linux-gnu",
    "linux-arm64": "aarch64-unknown-linux-gnu",
    "macos-x64": "x86_64-apple-darwin",
    "macos-arm64": "aarch64-apple-darwin",
}
DEFAULT_FEATURES = "automation,document,render-cpu,render-gpu,vulkan-interop"
NATIVE_FEATURES = frozenset(("session", "pty", "shared-io", "png", "accessibility", "winit", "render-cpu",
                             "render-gpu", "automation", "recording", "document", "interchange", "history-store",
                             "recognition", "persistence", "native-offscreen"))
ENVIRONMENT = ("DEVELOPER_DIR", "VK_ICD_FILENAMES", "VK_DRIVER_FILES", "WGPU_BACKEND",
               "WGPU_ADAPTER_NAME", "XDG_RUNTIME_DIR")


PROBE = "scripts/tool_probe.py"  # Runs in isolated product trees, so it needs only build_identity.SOURCES.


def name(kind, host):
    return kind + "_" + host.replace("-", "_")


def hardware(acceptance, gpu):
    return acceptance in ("gizmo", "all") and gpu != "none"


def declarations(files, context):
    """Declare identical recipes on each host; only selected products probe tools."""
    if context.tools_glibc and not re.fullmatch(r"2\.[0-9]+", context.tools_glibc):
        raise ValueError("TERMINAL_ENGINE_GLIBC must be 2.MINOR")
    inputs = sorted(set(source_files(files)) | set(definition(files)) | set(build_identity.SOURCES) | {PROBE})
    compilation = sorted({*workspace_files(*LIBRARIES, files=files), "scripts/tool_compile.py",
                          "scripts/native-build-env.sh", PROBE, *build_identity.SOURCES})
    version = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]["version"]
    products = {}
    native = bool(NATIVE_FEATURES.intersection(context.external_features.split(","))) or context.external_acceptance != "none"
    compiler = ("settings", "cargo", "rust", "cc", "cxx", "ar", "ld")
    native_inputs = ("zig", "native-sources", "tic")
    for host, target in HOSTS.items():
        consumer = name("external_consumer", host)
        args = ["--features", context.external_features, "--acceptance", context.external_acceptance,
                "--gpu", context.external_gpu]
        if context.external_source:
            args += ["--source", context.external_source]
        probe = ["python3", "-B", PROBE, "consumer", target,
                 context.external_source, context.external_features, context.external_acceptance]
        products[consumer] = {
            "generated": inputs, "isolated": True, "empty_files": empty_files(ROOT, inputs),
            "requires": [host, "external-gpu"] if hardware(context.external_acceptance, context.external_gpu) else [host],
            "target": target, "tools": {
                "build": build_identity.probe(*compiler, f"std={target}", *(native_inputs if native else ()),
                                              *(("terminal",) if context.external_acceptance != "none" else ())),
                "inputs": probe}, "environment": ENVIRONMENT,
            "settings": {"source": context.external_source, "features": context.external_features,
                         "acceptance": context.external_acceptance, "gpu": context.external_gpu},
            "verify": {"policy": "external-consumer", "baseline": "none"},
            "command": ["bash", "scripts/check-external-consumer-producer.sh", *args],
        }
        if not target.endswith("-linux-gnu"):
            continue
        suffix = f"-glibc{context.tools_glibc}" if context.tools_glibc else ""
        archive = f"terminal-engine-tools-{version}-{target}{suffix}.tar.gz"
        binary = name("tools_binaries", host)
        products[binary] = {
            "generated": compilation, "isolated": True, "empty_files": empty_files(ROOT, compilation),
            "requires": [host], "target": target, "outputs": [*BINARIES, "PLATFORM.txt"],
            "tools": {"build": build_identity.probe(*compiler, f"std={target}", *native_inputs),
                      "inputs": ["python3", "-B", PROBE, "tools", target, context.tools_glibc]},
            "environment": ENVIRONMENT,
            "settings": {"glibc": context.tools_glibc},
            "command": ["env", f"TERMINAL_ENGINE_GLIBC={context.tools_glibc}",
                        "python3", "-B", "scripts/tool_compile.py"],
        }
        products[name("tools_archive", host)] = {
            "generated": inputs, "isolated": True, "empty_files": empty_files(ROOT, inputs),
            "requires": [host], "target": target, "outputs": [archive], "dependencies": [binary],
            "tools": {"inputs": ["python3", "-B", PROBE, "archive", target]},
            "environment": [*ENVIRONMENT, "SOURCE_DATE_EPOCH"],
            "settings": {"glibc": context.tools_glibc},
            "command": ["env", f"TERMINAL_ENGINE_GLIBC={context.tools_glibc}", f"TE_TOOLS_HOST={host}",
                        f"TE_TOOLS_TARGET={target}", "bash", "scripts/package-tools-producer.sh"],
        }
    return products


def controls(parser, recovery=False):
    add_arguments(parser)
    parser.add_argument("--gihon-store", type=Path)
    parser.add_argument("--gihon-base")
    parser.add_argument("--gihon-resume")
    parser.add_argument("--gihon-checkpoint-log", type=Path)
    parser.add_argument("--gihon-inventory", type=Path)
    parser.add_argument("--gihon-prior-inventory", type=Path)
    parser.add_argument("--gihon-plan", action="store_true")
    if recovery:
        parser.add_argument("--gihon-recover", help="recover the exact archive of a trusted build pin without rebuilding")
        parser.add_argument("--output", type=Path, default=ROOT / "target/packages")


def execute(product, context, args, *, fresh=False):
    import ci_graph
    return ci_graph.run_local((product,), context, program=args.gihon, digest=args.gihon_sha256,
                              store=args.gihon_store, base=args.gihon_base, resume=args.gihon_resume,
                              checkpoint_log=args.gihon_checkpoint_log, inventory=args.gihon_inventory,
                              prior_inventory=args.gihon_prior_inventory, explain=args.gihon_plan,
                              fresh=fresh, capabilities=("external-gpu",) if fresh else ())


def deliver(product, pin, args):
    """Recover exact stored bytes; never regenerate an archive during delivery."""
    import ci_graph
    args.output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".tools-recover-", dir=args.output) as temporary:
        recovered = Path(temporary, "recovered")
        ci_graph.recover(pin, (product,), recovered, program=args.gihon, digest=args.gihon_sha256,
                         store=args.gihon_store)
        entries = list((recovered / product).iterdir())
        if len(entries) != 1 or not entries[0].name.endswith(".tar.gz") or not entries[0].is_file():
            raise ValueError("The stored tools product must contain exactly one archive")
        archive = entries[0]
        with archive.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        destination = args.output / archive.name
        os.replace(archive, destination)
    return {"archive": str(destination), "sha256": digest}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    tools = sub.add_parser("tools", help="build or recover the GNU/Linux host tools archive")
    controls(tools, recovery=True)
    tools.add_argument("--target", choices=("x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"),
                       help="stored tools target for recovery on a different host")
    consumer = sub.add_parser("consumer", help="run a locked independent offline consumer without workspace patches")
    consumer.add_argument("--source", type=Path, default=ROOT)
    consumer.add_argument("--features", default=DEFAULT_FEATURES)
    consumer.add_argument("--acceptance", choices=("none", "gizmo", "terma", "remote", "all"), default="none")
    consumer.add_argument("--gpu", choices=("none", "auto", "required"), default="none",
                          help="Gizmo GPU mode; auto and required always run fresh")
    controls(consumer)
    args = parser.parse_args()
    for variable in ("GHOSTTY_SOURCE_ARCHIVE", "GHOSTTY_SOURCE_DIR", "GHOSTTY_ZIG_SYSTEM_DIR",
                     "CARGO_TARGET_DIR"):
        if os.environ.get(variable):
            os.environ[variable] = str(Path(os.environ[variable]).resolve())
    from ci_graph import host
    current = host()
    if args.command == "tools" and args.gihon_recover and args.target:
        current = next(label for label, target in HOSTS.items() if target == args.target)
    elif current not in HOSTS or args.command == "tools" and not current.startswith("linux-"):
        parser.error("This command needs a supported native Unix host; use --target for tools recovery")
    if args.command == "tools":
        product = name("tools_archive", current)
        if args.target and not args.gihon_recover:
            parser.error("--target only selects an existing archive during recovery")
        if args.gihon_recover:
            if args.gihon_plan or args.gihon_base or args.gihon_resume or args.gihon_checkpoint_log:
                parser.error("Recovery cannot plan, build or resume")
            result = {"digest": args.gihon_recover}
        else:
            result = execute(product, Context(tools_glibc=os.environ.get("TERMINAL_ENGINE_GLIBC", "")), args)
        if not args.gihon_plan:
            result = {"pin": result["digest"], **deliver(product, result["digest"], args)}
    else:
        source = args.source.resolve(strict=True)
        context = Context(external_source="" if source == ROOT else str(source),
                          external_features=args.features, external_acceptance=args.acceptance, external_gpu=args.gpu)
        fresh = hardware(args.acceptance, args.gpu)
        if fresh and (args.gihon_base or args.gihon_resume or args.gihon_checkpoint_log):
            parser.error("GPU acceptance needs a fresh run, not a base, resume or checkpoint")
        product = name("external_consumer", current)
        result = execute(product, context, args, fresh=fresh)
        if not args.gihon_plan:
            result = {"pin": result["digest"], "products": [product], "fresh_hardware": fresh}
    print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"Tools product failed: {error}")
