"""Declare native GPU checks for the shared Gihon graph.

Linux Vulkan retains the shared Linux VT dependency. Other native targets build
VT with their own compiler inside the portable consumer, never a Linux archive.
"""

from build_identity import SOURCES, probe
from products import definition
from release_checks import linux_check

SDK_ENVIRONMENT = ("SDKROOT", "DEVELOPER_DIR", "VCToolsVersion", "WindowsSDKVersion", "INCLUDE", "LIB", "LIBPATH")
BUILD_PARTS = ("settings", "cargo", "rust", "cc", "cxx", "ar", "ld", "zig", "native-sources")


def declarations(files, context):
    """Return native compile and physical Metal declarations without probing this host."""
    sources, _ = linux_check("vulkan", files=files)
    sources = sorted(set(sources) | set(definition(files)) | set(SOURCES) |
                     {"scripts/gpu_products.py", "scripts/gpu-producer.py"})
    products = {}
    for name, target, capability, backend in (
        ("gpu_metal", "aarch64-apple-darwin", "macos-arm64", "metal"),
        ("gpu_dx12", "x86_64-pc-windows-msvc", "windows-x64", "dx12"),
        # The existing physical runner admits both Intel and Apple Silicon.
        # Gihon records the actual host and rustc triple with this receipt.
        ("gpu_hardware_metal", "apple-darwin", "trusted-metal-gpu", "metal"),
    ):
        hardware = name == "gpu_hardware_metal"
        tools = {
            "build": probe(*BUILD_PARTS), "bash": ["bash", "--version"],
            "python": ["python3", "--version"],
            "native_sdk": ["python3", "-B", "scripts/gpu-producer.py", "tools", backend],
        }
        products[name] = {
            "generated": sources, "target": target, "requires": [capability], "tools": tools,
            "environment": (*SDK_ENVIRONMENT, "GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT") if hardware else SDK_ENVIRONMENT,
            "settings": {"backend": backend, "native_vt": target},
            "verify": {"policy": "physical-metal-readback-rebind" if hardware else "native-gpu-compilation",
                       "baseline": "none"},
            "command": ["python3", "-B", "scripts/gpu-producer.py",
                        "hardware" if hardware else "build", backend, target],
        }
    products.update(local_declarations(sources))
    return products


HOSTS = {
    "linux-x64": ("x86_64-unknown-linux-gnu", "vulkan"),
    "linux-arm64": ("aarch64-unknown-linux-gnu", "vulkan"),
    "macos-arm64": ("aarch64-apple-darwin", "metal"),
    "macos-x64": ("x86_64-apple-darwin", "metal"),
    "windows-x64": ("x86_64-pc-windows-msvc", "dx12"),
}
TARGETS = ("x86_64-pc-windows-gnu", "x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc",
           "x86_64-apple-darwin", "aarch64-apple-darwin")


def local_name(mode, target, host, offline=False):
    return "_".join(("gpu", mode, (target or "native").replace("-", "_"),
                     "on", host.replace("-", "_"))) + ("_offline" if offline else "")


def local_declarations(sources):
    """Declare all local hosts and targets without inspecting the current machine."""
    products = {}
    for host, (native, backend) in HOSTS.items():
        for mode in ("prepare", "check", "build", "hardware"):
            targets = TARGETS if mode == "prepare" else ("", *TARGETS) if mode == "check" else ("",)
            if mode == "hardware" and backend == "vulkan":
                continue  # The existing public hardware mode admits only Metal and DX12.
            for target in targets:
                for offline in (False,) if mode == "prepare" else (False, True):
                    command = ["bash", "scripts/gpu-portability-producer.sh", mode]
                    if target:
                        command.extend(("--target", target))
                    if mode == "hardware":
                        command.extend(("--backend", backend))
                    if offline:
                        command.append("--offline")
                    tools = {"bash": ["bash", "--version"], "python": ["python3", "--version"]}
                    if mode == "prepare":
                        tools["build"] = probe("settings", "rust")
                        tools["rustup"] = ["rustup", "--version"]
                    else:
                        tools["build"] = probe(*BUILD_PARTS, *((f"std={native}",) if not target else ()))
                        if target:
                            tools["private_std"] = ["python3", "-B", "scripts/gpu-producer.py", "private-std", target]
                        if backend != "vulkan":
                            tools["native_sdk"] = ["python3", "-B", "scripts/gpu-producer.py", "tools", backend]
                    products[local_name(mode, target, host, offline)] = {
                        "generated": sources, "target": target or native,
                        "requires": [host, "local-gpu-hardware"] if mode == "hardware" else [host],
                        "environment": () if mode == "prepare" else SDK_ENVIRONMENT, "tools": tools,
                        "verify": {"policy": f"local-gpu-{mode}", "baseline": "none"}, "command": command,
                    }
    return products


def main():
    import argparse
    import json
    import os
    from pathlib import Path
    import shutil
    import subprocess
    import sys

    if len(sys.argv) == 1 or any(value in ("-h", "--help") for value in sys.argv[1:]):
        bash = shutil.which("bash")
        if bash is None:
            raise ValueError("Missing native GPU tool: bash")
        subprocess.run([str(Path(bash).absolute()), str(Path(__file__).with_name("gpu-portability-producer.sh")),
                        "--help"], check=True)
        return
    parser = argparse.ArgumentParser(description="Run a portable GPU check through the shared Gihon graph.")
    parser.add_argument("mode", choices=("prepare", "check", "build", "hardware"))
    parser.add_argument("--target", choices=TARGETS, default="")
    parser.add_argument("--backend", choices=("metal", "dx12"), default="")
    parser.add_argument("--offline", action="store_true")
    args = parser.parse_args()
    if args.target and args.mode not in ("prepare", "check"):
        parser.error("--target is only valid for check or prepare")
    if args.backend and args.mode != "hardware":
        parser.error("--backend is only valid for hardware")
    if args.mode == "prepare" and (not args.target or args.offline):
        parser.error("prepare requires --target and network access")
    from ci_graph import host, run_local
    current = host()
    if args.mode == "hardware":
        if os.environ.get("GITHUB_ACTIONS") == "true":
            parser.error("Actions hardware checks must use the admitted hardware job")
        if not args.backend or args.backend != HOSTS[current][1] or args.backend == "vulkan":
            parser.error("hardware requires --backend metal on macOS or --backend dx12 on Windows")
    product = local_name(args.mode, args.target, current, args.offline)
    result = run_local((product,), fresh=args.mode in ("prepare", "hardware"),
                       capabilities=("local-gpu-hardware",) if args.mode == "hardware" else ())
    print(json.dumps({"pin": result["digest"], "products": [product]}, sort_keys=True))


if __name__ == "__main__":
    main()
