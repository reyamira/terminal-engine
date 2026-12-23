#!/usr/bin/env python3
"""Validate the five installed Linux SDK distributions without executing them."""

import hashlib
import json
from pathlib import PurePosixPath
import re
import tarfile
import xml.etree.ElementTree as ET
import zipfile

from products import DISTRIBUTIONS, HISTORICAL_DISTRIBUTIONS, TARGET, package_name

LANGUAGES = tuple(DISTRIBUTIONS)


def find_package(directory, language, version):
    """Return the one package of this language: the current identity, or the one its signed release used."""
    identities = [DISTRIBUTIONS[language], HISTORICAL_DISTRIBUTIONS.get((language, version))]
    names = [item.archive.format(version=version, target=TARGET) for item in identities if item]
    found = [directory / name for name in names if (directory / name).exists()]
    if len(found) != 1:
        raise ValueError(f"Expected exactly one {language} package named {' or '.join(names)} in {directory}")
    return found[0]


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
    version = record["version"]
    declared = DISTRIBUTIONS[language]
    historical = HISTORICAL_DISTRIBUTIONS.get((language, version))
    # The file name selects the identity: a checkout can still have the version of the signed release.
    if historical and path.name == historical.archive.format(version=version, target=TARGET):
        declared = historical
    elif path.name != package_name(language, version):
        raise ValueError(f"Unexpected {language} distribution identity: {path}")
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"{language} distribution is not a regular file: {path}")
    entries = package_entries(path, language)
    metadata = declared.metadata
    build = json.loads(entries[metadata + "BUILD.json"])
    if build != record:
        raise ValueError(f"{language} build metadata differs from the tested C SDK")
    if hashlib.sha256(entries[declared.library]).hexdigest() != record["target"]["library_sha256"]:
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
        manifest = entries[metadata + "Package.swift"].decode()
        if (f'name: "{declared.identity}"' not in manifest
                or metadata + "Sources/TerminalEngine/terminal_engine_bindings.swift" not in entries):
            raise ValueError("Swift package has a different product identity")
    elif language == "kotlin":
        manifest = entries["META-INF/MANIFEST.MF"].decode().replace("\r\n", "\n")
        if (f"Implementation-Title: {declared.identity}\n" not in manifest
                or f"Implementation-Version: {version}\n" not in manifest
                or metadata + "CONSUMING.txt" not in entries):
            raise ValueError("Kotlin JAR has a different implementation identity")
    elif language == "typescript":
        manifest = json.loads(entries[metadata + "package.json"])
        if (manifest["name"] != declared.identity or manifest["version"] != version
                or not entries[metadata + "native/bridge.node"].startswith(b"\x7fELF\x02\x01")):
            raise ValueError("Node package has a different npm identity")
        if declared is not historical:
            validate_bundled_node(entries, metadata, manifest, record)
    elif language == "go":
        manifest = entries[metadata + "go.mod"].decode()
        if not re.search(rf"^module {re.escape(declared.identity)}\s*$", manifest, re.M):
            raise ValueError("Go archive has a different module identity")
        if metadata + "include/terminal-engine-interop.h" not in entries or metadata + "schema.json" not in entries:
            raise ValueError("Go module is missing its native interface")
    else:
        manifest = ET.fromstring(entries["TerminalEngine.nuspec"])
        values = {item.tag.rsplit("}", 1)[-1]: item.text for item in manifest.iter()}
        if (values.get("id") != declared.identity or values.get("version") != version
                or not entries["lib/net10.0/TerminalEngine.dll"].startswith(b"MZ")):
            raise ValueError("C# distribution has a different NuGet identity")
    return path


def validate_bundled_node(entries, root, manifest, record):
    """Require the CLI, both module entries and native files that work without a platform package."""
    if manifest.get("optionalDependencies") or manifest.get("dependencies") or manifest.get("scripts"):
        raise ValueError("The bundled Node package must not install or run anything else")
    if [manifest.get(key) for key in ("os", "cpu", "libc")] != [["linux"], ["x64"], ["glibc"]]:
        raise ValueError("The bundled Node package must select only Linux x64 glibc")
    if manifest["engines"] != {"node": ">=18"}:
        raise ValueError("The bundled Node package has a different Node requirement")
    commands = manifest["bin"]
    if set(commands) != {"terminal-engine-node"}:
        raise ValueError("The bundled Node package has a different command")
    for name in (manifest["main"], manifest["types"], *commands.values()):
        if not entries.get(root + name.removeprefix("./")):
            raise ValueError(f"The bundled Node package lacks its declared file: {name}")
    platform = json.loads(entries[root + "PLATFORM.json"])
    minimum = record["target"]["minimum_glibc"]
    bridge = platform["bridge"]["minimumGlibc"]
    if (platform["schema"] != 1 or platform["rustTarget"] != TARGET
            or platform["npmTarget"] != "linux-x64-gnu" or platform["nodeApi"] != 8
            or platform["library"]["minimumGlibc"] != minimum
            or tuple(map(int, bridge.split("."))) > tuple(map(int, minimum.split(".")))):
        raise ValueError("The bundled Node package has a different native target")


def tested_package(directory, language, record):
    paths = list(directory.iterdir())
    if len(paths) != 1:
        raise ValueError(f"Expected exactly one tested {language} package in {directory}")
    # A new build must have the current identity, even if its version has a historical one.
    if paths[0].name != package_name(language, record["version"]):
        raise ValueError(f"Unexpected tested {language} package name: {paths[0].name}")
    return validate_package(paths[0], language, record)
