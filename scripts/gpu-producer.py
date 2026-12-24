#!/usr/bin/env python3
"""Probe native GPU build tools or execute the real portable consumer under Gihon."""

import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


def output(*command):
    return subprocess.check_output(command, text=True, stderr=subprocess.STDOUT).strip()


def executable(name):
    path = shutil.which(name)
    if path is None:
        raise ValueError(f"Missing native GPU tool: {name}")
    with Path(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def tools(backend):
    """Probe the compiler, linker and SDK that this host will actually use."""
    effective = {
        "rustc": output(os.environ.get("RUSTC", "rustc"), "-Vv"),
        "zig": output(os.environ.get("ZIG", "zig"), "version"),
        "zig_executable": executable(os.environ.get("ZIG", "zig")),
        "rust_wrappers": {name: executable(os.environ[name])
                          for name in ("RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER") if os.environ.get(name)},
    }
    if backend == "metal":
        if sys.platform != "darwin":
            raise ValueError("Metal requires a native macOS host")
        return {**effective, "os": platform.mac_ver()[0], "machine": platform.machine(),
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
        with kernel.open("rb") as stream:
            sdk_digest = hashlib.file_digest(stream, "sha256").hexdigest()
        return {**effective, "os": platform.version(), "machine": platform.machine(),
                "cl": executable("cl.exe"), "link": executable("link.exe"),
                "vc_tools": os.environ["VCToolsVersion"], "windows_sdk": version,
                "kernel32": sdk_digest}
    if backend == "vulkan":
        if not sys.platform.startswith("linux"):
            raise ValueError("Vulkan compilation requires a native Linux host")
        return {**effective, "os": platform.release(), "machine": platform.machine(),
                "cc": output(os.environ.get("CC", "cc"), "--version"),
                "linker": output("ld", "--version"), "libc": platform.libc_ver()}
    raise ValueError(f"Unknown GPU backend: {backend}")


def tree_digest(path):
    """Fingerprint explicit local source and package overrides, including linked content."""
    digest = hashlib.sha256()

    def visit(current, name, ancestors):
        resolved = current.resolve(strict=True)
        if current.is_dir():
            if resolved in ancestors:
                raise ValueError(f"Directory link cycle in GPU input: {current}")
            for child in sorted(current.iterdir()):
                visit(child, name + "/" + child.name, ancestors | {resolved})
        elif current.is_file():
            digest.update(name.encode() + b"\0")
            with current.open("rb") as stream:
                digest.update(hashlib.file_digest(stream, "sha256").digest())
        else:
            raise ValueError(f"Expected a regular GPU input: {current}")

    visit(path, "", set())
    return digest.hexdigest()


def local_tools(target):
    rustc = os.environ.get("RUSTC", "rustc")
    version = output(rustc, "-Vv")
    fields = dict(line.split(": ", 1) for line in version.splitlines() if ": " in line)
    libraries = Path(output(rustc, "--print", "target-libdir", "--target", target))
    if not libraries.is_dir():
        cache = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target/gpu-portability"))
        libraries = (cache / "portability/rustup/toolchains" /
                     f"{fields['release']}-{fields['host']}" / "lib/rustlib" / target / "lib")
    overrides = {}
    for name in ("GHOSTTY_SOURCE_DIR", "GHOSTTY_ZIG_SYSTEM_DIR", "GHOSTTY_SOURCE_ARCHIVE"):
        if os.environ.get(name):
            overrides[name] = tree_digest(Path(os.environ[name]))
    return {"rustc": version, "target": target,
            "target_std": tree_digest(libraries) if libraries.is_dir() else "missing",
            "zig": output(os.environ.get("ZIG", "zig"), "version"),
            "zig_executable": executable(os.environ.get("ZIG", "zig")), "overrides": overrides}


def main():
    mode, backend, *arguments = sys.argv[1:]
    if mode == "local-tools" and not arguments:
        print(json.dumps(local_tools(backend), sort_keys=True))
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
    command = ["bash", "scripts/gpu-portability-producer.sh", mode]
    if mode == "hardware":
        command.extend(("--backend", backend))
    subprocess.run(command, cwd=ROOT, check=True)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        sys.exit(f"GPU producer failed: {error}")
