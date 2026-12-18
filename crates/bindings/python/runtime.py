"""Validate the wheel's native input before ctypes loads it."""

import hashlib
import json
from pathlib import Path
import platform
import struct
import sys


def _manifest():
    root = Path(__file__).resolve().parent
    return root, json.loads((root / "_build.json").read_text())


def validate_library():
    root, info = _manifest()
    target = info["target"]
    architecture = platform.machine().lower()
    architecture = {"amd64": "x86_64", "arm64": "aarch64"}.get(architecture, architecture)
    if (target["os"] != sys.platform or target["architecture"] != architecture
            or struct.calcsize("P") != 8):
        raise ImportError("Terminal Engine wheel does not match this operating system and architecture")
    name = {"linux": "libterminal_engine_bindings.so", "darwin": "libterminal_engine_bindings.dylib"}[sys.platform]
    try:
        with (root / name).open("rb") as library:
            hasher = hashlib.sha256()
            buffer = bytearray(128 * 1024)
            view = memoryview(buffer)
            while size := library.readinto(buffer):
                hasher.update(view[:size])
            digest = hasher.hexdigest()
    except OSError as error:
        raise ImportError("Terminal Engine native library is missing; reinstall the complete wheel") from error
    if digest != target["library_sha256"]:
        raise ImportError("Terminal Engine native library does not match this wheel; reinstall the complete wheel")


def validate_api(native_json):
    _, info = _manifest()
    native = json.loads(native_json)
    if (native["engine_version"] != info["engine_version"]
            or native["features"] != info["features"]):
        raise ImportError("Terminal Engine native version or features do not match this wheel; reinstall the complete wheel")
