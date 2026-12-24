#!/usr/bin/env python3
"""Validate the installed Linux SDK distributions without executing them.

`retain` copies one supplied package for a client check and validates the copy against
the installed SDK. It prints the path of the copy. A wheel also gets its checksum file.

require_checked_payload proves that a release package is a checked package with only its source commit added.
"""

import argparse
from email.parser import BytesParser
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import shutil
import sys
import tarfile
import xml.etree.ElementTree as ET
import zipfile
import zlib

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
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


def validate_notices(entries, root, language, record):
    """Require the project licenses and every component notice of the tested SDK below ROOT."""
    for name in ("LICENSE-MIT", "LICENSE-APACHE"):
        if not entries[root + name].strip():
            raise ValueError(f"Missing {language} project license: {name}")
    inventory = json.loads(entries[root + "notices/license-inventory.json"])
    if (inventory["schema"] != 2 or inventory["version"] != record["version"]
            or inventory["features"] != record["features"] or inventory["target"] != TARGET
            or not all(inventory[key] for key in ("cargo", "native", "rust"))
            or not entries[root + "notices/REDISTRIBUTION.txt"].strip()):
        raise ValueError(f"{language} notices do not match the tested SDK")
    notices = [*inventory["rust"], *(name for group in ("cargo", "native")
               for component in inventory[group] for name in component["notices"])]
    for name in notices:
        if ".." in PurePosixPath(name).parts or not entries[root + "notices/" + name].strip():
            raise ValueError(f"Missing {language} component notice: {name}")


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
    validate_notices(entries, metadata, language, record)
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


def wheel_version(record):
    """Return the PEP 440 version of the full-feature wheel. Engine versions are X.Y.Z or X.Y.Z-rc.N."""
    return record["version"].replace("-rc.", "rc") + "+directory"


def wheel_name(record):
    return f"terminal_engine_bindings-{wheel_version(record)}-py3-none-linux_x86_64.whl"


def wheel_record(path):
    """Return the SDK build record that a wheel keeps in its own build metadata."""
    build = json.loads(package_entries(path, "python")["terminal_engine_bindings/_build.json"])
    return {"schema": 1, "name": "terminal-engine-c", "version": build["engine_version"],
            **{key: build[key] for key in ("features", "target", "source")}}


def validate_wheel(path, record):
    """Require the full-feature wheel identity, its notices and the exact tested native bytes."""
    version = wheel_version(record)
    if path.name != wheel_name(record):
        raise ValueError(f"Unexpected Python distribution identity: {path}")
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"Python distribution is not a regular file: {path}")
    entries = package_entries(path, "python")
    module, metadata = "terminal_engine_bindings/", f"terminal_engine_bindings-{version}.dist-info/"
    build = json.loads(entries[module + "_build.json"])
    expected = {"engine_version": record["version"], "version": version, "variant": "directory",
                **{key: record[key] for key in ("features", "target", "source")}}
    if any(build[key] != value for key, value in expected.items()):
        raise ValueError("Python build metadata differs from the tested C SDK")
    library = entries[module + "libterminal_engine_bindings.so"]
    if hashlib.sha256(library).hexdigest() != record["target"]["library_sha256"]:
        raise ValueError("Python distribution contains a different native library")
    if hashlib.sha256(entries[module + "_schema.json"]).hexdigest() != build["schema_sha256"]:
        raise ValueError("Python distribution contains a different SDK schema")
    project = BytesParser().parsebytes(entries[metadata + "METADATA"])
    wheel = BytesParser().parsebytes(entries[metadata + "WHEEL"])
    if (project["Name"] != "terminal-engine-bindings" or project["Version"] != version
            or project.get_all("Requires-Dist") or wheel.get_all("Tag") != ["py3-none-linux_x86_64"]):
        raise ValueError("Python wheel has a different package identity or target")
    validate_notices(entries, metadata + "licenses/", "Python", record)
    return path


def tested_package(directory, language, record):
    paths = list(directory.iterdir())
    if len(paths) != 1:
        raise ValueError(f"Expected exactly one tested {language} package in {directory}")
    # A new build must have the current identity, even if its version has a historical one.
    if paths[0].name != package_name(language, record["version"]):
        raise ValueError(f"Unexpected tested {language} package name: {paths[0].name}")
    return validate_package(paths[0], language, record)


def c_archive_name(record):
    from native_package import sdk_archive_name
    features = record["features"]
    if features not in (["local"], ["local", "remote"], ["local", "remote", "device"],
                        ["local", "remote", "device", "directory"]):
        raise ValueError("C archive has an invalid feature set")
    return sdk_archive_name(record["version"], features[-1] if len(features) > 1 else "")


def c_archive_record(path):
    """Read the archived build record without extracting or executing its payload."""
    try:
        with tarfile.open(path, "r:gz") as archive:
            records = [item for item in archive if len(PurePosixPath(item.name).parts) == 2
                       and PurePosixPath(item.name).name == "BUILD.json"]
            if len(records) != 1 or not records[0].isfile():
                raise ValueError("C archive must contain one regular BUILD.json")
            return json.load(archive.extractfile(records[0]))
    except (OSError, tarfile.TarError, KeyError, TypeError) as error:
        raise ValueError(f"Invalid C SDK archive: {error}") from error


def validate_c_archive(path, record):
    """Check the complete C SDK payload, including checksums and its one library link."""
    try:
        return _validate_c_archive(path, record)
    except (OSError, tarfile.TarError, KeyError, TypeError, AttributeError) as error:
        raise ValueError(f"Invalid C SDK archive: {error}") from error


def _validate_c_archive(path, record):
    from native_package import GLIBC_LIMIT, numeric
    from package_files import ROOT
    if path.is_symlink() or not path.is_file() or path.name != c_archive_name(record):
        raise ValueError("C archive has a different package identity")
    target = record["target"]
    if (record["schema"] != 1 or record["name"] != "terminal-engine-c"
            or target["os"] != "linux" or target["architecture"] != "x86_64"
            or not target["minimum_glibc"]
            or numeric(target["minimum_glibc"]) > numeric(GLIBC_LIMIT)):
        raise ValueError("C archive has a different native target")
    root = path.name.removesuffix(".tar.gz")
    payload, directories, links, seen = {}, set(), {}, set()
    executable = set()
    with tarfile.open(path, "r:gz") as archive:
        for item in archive:
            name = PurePosixPath(item.name)
            if (not item.name or name.is_absolute() or ".." in name.parts
                    or "\\" in item.name or item.name.rstrip("/") != name.as_posix()
                    or name.parts[0] != root or name.as_posix() in seen
                    or (not item.isdir() and item.name != name.as_posix())):
                raise ValueError(f"Invalid or duplicate C archive member: {item.name}")
            seen.add(name.as_posix())
            relative = name.relative_to(root).as_posix()
            if item.isdir():
                directories.add(relative)
            elif item.issym():
                links[relative] = item.linkname
            elif item.isfile():
                payload[relative] = archive.extractfile(item).read()
                if item.mode & 0o111:
                    executable.add(relative)
            else:
                raise ValueError(f"Non-package C archive member: {item.name}")
    if links != {"lib/libterminal_engine_interop.so": "libterminal_engine_interop.so.1"}:
        raise ValueError("C archive has different library links")
    required = {
        "BUILD.json", "schema.json", "SHA256SUMS", "LICENSE-MIT", "LICENSE-APACHE",
        "include/terminal-engine-interop.h", "lib/libterminal_engine_interop.so.1",
        "lib/pkgconfig/terminal-engine.pc", "bin/c-proof", "bin/sdk-proof",
        *(f"examples/{name}" for name in
          ("abi-contract.c", "c-proof.c", "scenario.c", "scenario.h", "sdk-proof.c", "python-proof.py")),
        "notices/license-inventory.json", "notices/REDISTRIBUTION.txt", "notices/NOTICE.txt",
        "notices/native/NOTICE",
    }
    if not required.issubset(payload):
        raise ValueError(f"C archive is missing files: {sorted(required - payload.keys())}")
    if json.loads(payload["BUILD.json"]) != record:
        raise ValueError("C archive build metadata differs from the tested SDK")
    if hashlib.sha256(payload["lib/libterminal_engine_interop.so.1"]).hexdigest() != target["library_sha256"]:
        raise ValueError("C archive contains a different native library")
    if (not {"bin/c-proof", "bin/sdk-proof"}.issubset(executable)
            or any(not payload[name].startswith(b"\x7fELF\x02\x01") for name in ("bin/c-proof", "bin/sdk-proof"))):
        raise ValueError("C archive is missing its compiled proof programs")
    if json.loads(payload["schema.json"])["features"] != record["features"]:
        raise ValueError("C archive schema has different features")
    if re.search(rb"^Version: (.+)$", payload["lib/pkgconfig/terminal-engine.pc"], re.M)[1].decode() != record["version"]:
        raise ValueError("C archive pkg-config version differs")
    for name in ("LICENSE-MIT", "LICENSE-APACHE"):
        if payload[name] != (ROOT / name).read_bytes():
            raise ValueError(f"C archive project license differs: {name}")
    validate_notices(payload, "", "C", record)
    inventory = json.loads(payload["notices/license-inventory.json"])
    notice_names = [*inventory["rust"], *(name for group in ("cargo", "native")
                    for component in inventory[group] for name in component["notices"])]
    for name in notice_names:
        relative = PurePosixPath(name)
        if relative.is_absolute() or ".." in relative.parts or relative.as_posix() != name:
            raise ValueError(f"Invalid C component notice: {name}")
        required.add("notices/" + name)
    required.update("notices/resources/" + item.name for item in (ROOT / "resources/ghostty/licenses").iterdir())
    if set(payload) != required or any(not data.strip() for name, data in payload.items() if name.startswith("notices/")):
        raise ValueError("C archive has missing or unexpected payload files")
    expected_directories = {"."}
    for name in (*payload, *links):
        expected_directories.update(parent.as_posix() for parent in PurePosixPath(name).parents)
    if directories != expected_directories:
        raise ValueError("C archive has missing or unexpected directories")
    digests = {name: hashlib.sha256(data).hexdigest() for name, data in payload.items() if name != "SHA256SUMS"}
    digests["lib/libterminal_engine_interop.so"] = target["library_sha256"]
    sums = "".join(f"{digest}  {name}\n" for name, digest in sorted(digests.items()))
    if payload["SHA256SUMS"].decode() != sums:
        raise ValueError("C archive files do not match SHA256SUMS")
    return path


def package_format(language):
    """Return the functions that name a package, read its build record and check it."""
    if language == "c":
        return c_archive_name, c_archive_record, validate_c_archive
    if language == "python":
        return wheel_name, wheel_record, validate_wheel
    build = DISTRIBUTIONS[language].metadata + "BUILD.json"
    return (lambda record: package_name(language, record["version"]),
            lambda path: json.loads(package_entries(path, language)[build]),
            lambda path, record: validate_package(path, language, record))


def provenance_files(language, names):
    """Name the members that a source commit changes: the build record and, if there is one, the file that covers it."""
    if language == "python":
        sums, = (name for name in names if name.endswith(".dist-info/RECORD"))
        return "terminal_engine_bindings/_build.json", sums
    if language == "c":
        root = names[0].partition("/")[0]
        return f"{root}/BUILD.json", f"{root}/SHA256SUMS"
    return (DISTRIBUTIONS[language].metadata + "BUILD.json",)


def require_checked_payload(language, package, checked, commit, dirty):
    """Require that PACKAGE is the CHECKED package, except for the commit in its build record.

    The caller must also check the file that covers this record. For C, validate_c_archive does that here.
    A wheel needs verify-wheel.py.
    """
    from native_archive import frame, load, names, read
    before, after = load(checked), load(package)
    changed = provenance_files(language, names(after))
    if frame(before, changed) != frame(after, changed):
        raise ValueError(f"The {language} package differs from the checked package outside {', '.join(changed)}")
    old, new = (json.loads(read(data, changed[0])) for data in (before, after))
    source = old["source"]
    if source["commit"] is not None or source["dirty"] is not None:
        raise ValueError(f"The checked {language} package already names a commit")
    if new != {**old, "source": {**source, "commit": commit, "dirty": dirty}}:
        raise ValueError(f"The {language} build record changes more than the source commit")
    _name, read_record, validate = package_format(language)
    validate(package, read_record(package))


def retain_package(language, package, sdk, directory):
    """Keep an exact copy of a package that another producer run made from this SDK."""
    from native_package import sdk_record, write_checksum
    if not package.is_absolute() or package.is_symlink() or not package.is_file():
        raise ValueError(f"Expected an absolute path of one regular package file: {package}")
    record = sdk_record(sdk)
    expected = wheel_name(record) if language == "python" else package_name(language, record["version"])
    if package.name != expected:
        raise ValueError(f"Expected the {language} package {expected}, found {package.name}")
    directory.mkdir(parents=True, exist_ok=True)
    retained = directory / expected
    if retained.exists():
        raise ValueError(f"The package already exists: {retained}")
    shutil.copyfile(package, retained)
    # Check the copy that the client uses, not a path that can change after the check.
    if language == "python":
        validate_wheel(retained, record)
        schema = package_entries(retained, "python")["terminal_engine_bindings/_schema.json"]
        if json.loads(schema) != json.loads((sdk / "schema.json").read_bytes()):
            raise ValueError("The wheel contains a different schema than the SDK")
        write_checksum(retained)
    else:
        validate_package(retained, language, record)
    return retained


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    command = commands.add_parser("retain")
    command.add_argument("language", choices=("python", *LANGUAGES))
    command.add_argument("package", type=Path)
    command.add_argument("sdk", type=Path)
    command.add_argument("directory", type=Path)
    args = parser.parse_args()
    try:
        print(retain_package(args.language, args.package, args.sdk, args.directory))
    except (OSError, ValueError, KeyError, TypeError, EOFError, tarfile.TarError, zipfile.BadZipFile, zlib.error,
            ET.ParseError) as error:
        parser.exit(1, f"Invalid {args.language} package: {error}\n")


if __name__ == "__main__":
    main()
