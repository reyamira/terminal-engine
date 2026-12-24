#!/usr/bin/env python3
"""Probe platform SDK facts or execute the real portable GPU consumer under Gihon."""

import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys

from build_identity import file_digest
from cargo_inputs import tree_digest

ROOT = Path(__file__).resolve().parents[1]


def output(*command):
    return subprocess.check_output(command, text=True, stderr=subprocess.STDOUT).strip()


def executable(name):
    path = shutil.which(name)
    if path is None:
        raise ValueError(f"Missing native GPU tool: {name}")
    return file_digest(path)


def msvc_directory():
    """Select the initialized native MSVC tools before Git Bash can shadow them."""
    root = os.environ.get("VCToolsInstallDir")
    if not root:
        return None
    directory = Path(root) / "bin/Hostx64/x64"
    for name in ("cl.exe", "link.exe"):
        if not (directory / name).is_file():
            raise ValueError(f"The initialized MSVC tool is missing: {directory / name}")
    return directory


def tools(backend):
    """Keep only platform SDK facts here; the shared probe owns build settings and tools."""
    if backend == "metal":
        if sys.platform != "darwin":
            raise ValueError("Metal requires a native macOS host")
        return {"os": platform.mac_ver()[0], "machine": platform.machine(),
                "clang": output("xcrun", "clang", "--version"),
                "linker": output("xcrun", "ld", "-v"),
                "sdk": output("xcrun", "--show-sdk-version"),
                "sdk_build": output("xcrun", "--show-sdk-build-version")}
    if backend == "dx12":
        if sys.platform != "win32":
            raise ValueError("DX12 requires a native Windows host")
        sdk = Path(os.environ["WindowsSdkDir"])
        version = os.environ["WindowsSDKVersion"].rstrip("\\/")
        kernel = sdk / "Lib" / version / "um/x64/kernel32.lib"
        compiler_directory = msvc_directory()
        compiler = str(compiler_directory / "cl.exe") if compiler_directory else "cl.exe"
        default_linker = str(compiler_directory / "link.exe") if compiler_directory else "link.exe"
        return {"os": platform.version(), "machine": platform.machine(),
                "cl": executable(compiler),
                "link": executable(os.environ.get("CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER", default_linker)),
                "vc_tools": os.environ["VCToolsVersion"], "windows_sdk": version,
                "kernel32": file_digest(kernel)}
    raise ValueError(f"Unknown GPU backend: {backend}")


def private_standard_library(target):
    """Identify the private target fallback that the public prepare command installs."""
    rustc = os.environ.get("RUSTC", "rustc")
    version = output(rustc, "-Vv")
    fields = dict(line.split(": ", 1) for line in version.splitlines() if ": " in line)
    global_std = Path(output(rustc, "--print", "target-libdir", "--target", target))
    if global_std.is_dir() and any(global_std.glob("libstd-*.rlib")):
        return {"global": sorted(path.name for path in global_std.iterdir())}
    cache = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target/gpu-portability"))
    libraries = (cache / "portability/rustup/toolchains" /
                 f"{fields['release']}-{fields['host']}" / "lib/rustlib" / target / "lib")
    if not libraries.is_dir() or not any(libraries.glob("libstd-*.rlib")):
        raise ValueError(f"No global or prepared private Rust standard library for {target}; run prepare first")
    return {"private": tree_digest(libraries)}


def main():
    if sys.argv[1:] == ["msvc-bin"]:
        directory = msvc_directory()
        if directory is None:
            raise ValueError("The native MSVC environment is not initialized")
        print(directory)
        return
    mode, backend, *arguments = sys.argv[1:]
    if mode == "private-std" and not arguments:
        print(json.dumps(private_standard_library(backend)))
        return
    if mode == "tools" and not arguments:
        print(json.dumps(tools(backend), sort_keys=True))
        return
    if mode not in ("build", "hardware") or len(arguments) != 1:
        raise ValueError("usage: gpu-producer.py tools BACKEND | {build|hardware} BACKEND TARGET")
    target, = arguments
    host = next(line.removeprefix("host: ") for line in output(os.environ.get("RUSTC", "rustc"), "-Vv").splitlines()
                if line.startswith("host: "))
    if host != target and not (mode == "hardware" and target == "apple-darwin" and host.endswith("-apple-darwin")):
        raise ValueError(f"Expected native {target} GPU producer, found {host}")
    tools(backend)
    for name in ("GHOSTTY_SOURCE_DIR", "GHOSTTY_ZIG_SYSTEM_DIR", "TE_NATIVE_SOURCE_DIR", "DOCS_RS", "CARGO_CFG_MIRI"):
        if name in os.environ:
            raise ValueError(f"GPU graph producers do not accept unverified {name}")
    if os.environ.get("TE_CI_VT") or os.environ.get("TE_CI_VT_MANIFEST_SHA256"):
        raise ValueError("Portable native GPU producers must build their own target's VT")
    bash = shutil.which("bash")
    if bash is None:
        raise ValueError("Missing native GPU tool: bash")
    command = [str(Path(bash).absolute()), "scripts/gpu-portability-producer.sh", mode]
    if mode == "hardware":
        command.extend(("--backend", backend))
    subprocess.run(command, cwd=ROOT, check=True)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        sys.exit(f"GPU producer failed: {error}")
