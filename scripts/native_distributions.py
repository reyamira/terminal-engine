#!/usr/bin/env python3
"""Validate the five installed Linux SDK distributions without executing them."""

import hashlib
import json
from pathlib import PurePosixPath
import re
import tarfile
import xml.etree.ElementTree as ET
import zipfile

LANGUAGES = ("swift", "kotlin", "typescript", "go", "csharp")
TARGET = "x86_64-unknown-linux-gnu"


def package_name(language, version):
    if language == "typescript":
        return f"terminal-engine-native-{version}.tgz"
    if language == "csharp":
        return f"TerminalEngine.{version}.nupkg"
    extension = "jar" if language == "kotlin" else "tar.gz"
    return f"terminal-engine-{language}-{version}-{TARGET}.{extension}"


def package_entries(path, language):
    """Read regular payloads; reject ambiguous paths and non-package archive members."""
    entries, names = {}, set()

    def member(name):
        relative = PurePosixPath(name)
        if (not name or relative.is_absolute() or ".." in relative.parts
                or "\\" in name or name.rstrip("/") != relative.as_posix()
                or relative.as_posix() in names):
            raise ValueError(f"Invalid or duplicate SDK package member: {name}")
        names.add(relative.as_posix())

    if language in ("swift", "typescript", "go"):
        with tarfile.open(path, "r:gz") as archive:
            for item in archive:
                member(item.name)
                if item.isdir():
                    continue
                if (language == "go" and item.issym()
                        and item.name == "terminal-engine-go/lib/libterminal_engine_interop.so"
                        and item.linkname == "libterminal_engine_interop.so.1"):
                    continue
                if not item.isfile():
                    raise ValueError(f"Non-regular SDK package member: {item.name}")
                entries[item.name] = archive.extractfile(item).read()
    else:
        with zipfile.ZipFile(path) as archive:
            for item in archive.infolist():
                member(item.filename)
                kind = (item.external_attr >> 16) & 0o170000
                if kind not in (0, 0o100000, 0o040000):
                    raise ValueError(f"Non-regular SDK package member: {item.filename}")
                if not item.is_dir():
                    entries[item.filename] = archive.read(item)
    if not entries:
        raise ValueError("SDK distribution has no files")
    # These are private replay clients, not SDK payloads. Language API unit tests
    # and source examples may remain in their normal package locations.
    for name, data in entries.items():
        parts = PurePosixPath(name).parts
        if (set(parts) & {"client", "clients", "replay.sh", "proof.ts", "proof.go", "native-proof"}
                or set(parts) & {".git", ".build", ".cache", "node_modules", ".env", ".npmrc", ".netrc"}
                or re.search(rb"-----BEGIN [A-Z ]*PRIVATE KEY-----", data)):
            raise ValueError(f"Private client, cache or secret in SDK distribution: {name}")
    return entries


def validate_package(path, language, record):
    """Require package identity, notices, provenance and the exact tested native bytes."""
    if path.is_symlink() or not path.is_file() or path.name != package_name(language, record["version"]):
        raise ValueError(f"Unexpected {language} distribution identity: {path}")
    entries = package_entries(path, language)
    root = {"swift": "swift-package/", "go": "terminal-engine-go/",
            "typescript": "package/"}.get(language, "")
    metadata = root + ("META-INF/terminal-engine/" if language == "kotlin" else "")
    build = json.loads(entries[metadata + "BUILD.json"])
    if build != record:
        raise ValueError(f"{language} build metadata differs from the tested C SDK")
    library = {
        "swift": "swift-package/lib/libterminal_engine_interop.so.1",
        "kotlin": "linux-x86-64/libterminal_engine_bindings.so",
        "typescript": "package/native/libterminal_engine_interop.so.1",
        "go": "terminal-engine-go/lib/libterminal_engine_interop.so.1",
        "csharp": "runtimes/linux-x64/native/libterminal_engine_interop.so",
    }[language]
    if hashlib.sha256(entries[library]).hexdigest() != record["target"]["library_sha256"]:
        raise ValueError(f"{language} distribution contains a different native library")
    for name in ("LICENSE-MIT", "LICENSE-APACHE"):
        if not entries[metadata + name].strip():
            raise ValueError(f"Missing {language} project license: {name}")
    inventory = json.loads(entries[metadata + "notices/license-inventory.json"])
    if (inventory["schema"] != 2 or inventory["version"] != record["version"]
            or inventory["features"] != record["features"] or inventory["target"] != TARGET
            or not all(inventory[key] for key in ("cargo", "native", "rust"))
            or not entries[metadata + "notices/REDISTRIBUTION.txt"].strip()):
        raise ValueError(f"{language} notices do not match the tested SDK")
    notices = [*inventory["rust"], *(name for group in ("cargo", "native")
               for component in inventory[group] for name in component["notices"])]
    for name in notices:
        if ".." in PurePosixPath(name).parts or not entries[metadata + "notices/" + name].strip():
            raise ValueError(f"Missing {language} component notice: {name}")
    if language == "swift":
        manifest = entries[root + "Package.swift"].decode()
        if 'name: "TerminalEngine"' not in manifest or root + "Sources/TerminalEngine/terminal_engine_bindings.swift" not in entries:
            raise ValueError("Swift package has a different product identity")
    elif language == "kotlin":
        manifest = entries["META-INF/MANIFEST.MF"].decode().replace("\r\n", "\n")
        if ("Implementation-Title: terminal-engine\n" not in manifest
                or f"Implementation-Version: {record['version']}\n" not in manifest
                or metadata + "CONSUMING.txt" not in entries):
            raise ValueError("Kotlin JAR has a different implementation identity")
    elif language == "typescript":
        manifest = json.loads(entries[root + "package.json"])
        if (manifest["name"] != "@terminal-engine/native" or manifest["version"] != record["version"]
                or not entries[root + "native/bridge.node"].startswith(b"\x7fELF\x02\x01")):
            raise ValueError("TypeScript package has a different native npm identity")
    elif language == "go":
        manifest = entries[root + "go.mod"].decode()
        if not re.search(r"^module github\.com/reyamira/terminal-engine/sdk/go\s*$", manifest, re.M):
            raise ValueError("Go archive has a different module identity")
        if root + "include/terminal-engine-interop.h" not in entries or root + "schema.json" not in entries:
            raise ValueError("Go module is missing its native interface")
    else:
        manifest = ET.fromstring(entries["TerminalEngine.nuspec"])
        values = {item.tag.rsplit("}", 1)[-1]: item.text for item in manifest.iter()}
        if (values.get("id") != "TerminalEngine" or values.get("version") != record["version"]
                or not entries["lib/net10.0/TerminalEngine.dll"].startswith(b"MZ")):
            raise ValueError("C# distribution has a different NuGet identity")
    return path


def tested_package(directory, language, record):
    paths = list(directory.iterdir())
    if len(paths) != 1:
        raise ValueError(f"Expected exactly one tested {language} package in {directory}")
    return validate_package(paths[0], language, record)
