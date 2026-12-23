#!/usr/bin/env python3
"""Seal compiled SDK clients, and save or open a baseline archive of them.

A baseline holds one native SDK (header, schema, library and C proofs) and one
compiled client for each language. ARCHIVE.sha256 must stay next to ARCHIVE.
Open runs nothing, but the clients are executables. Only replay trusted files.
"""

import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))

# Increase this when a saved replay.sh needs a different environment.
FORMAT = 1
NAME = "terminal-engine-sdk-baseline"
# replay-native-client.sh installs the library under test here in every client.
SLOT = Path("lib/libterminal_engine_interop.so.1")
CLIENT_FILES = ("replay.sh", "schema.json")
CHECKOUT = Path(__file__).resolve().parents[1]
LANGUAGES = ("c", "csharp", "go", "kotlin", "python", "swift", "typescript")

CACHES = {"__pycache__", ".build", ".cache", ".git", ".gradle", ".npm", ".nuget", ".swiftpm"}
SECRET_NAMES = {".env", ".netrc", ".npmrc", ".pypirc"}
SECRET_SUFFIXES = {".key", ".p12", ".pem", ".pfx"}
PRIVATE_KEY = re.compile(rb"-----BEGIN [A-Z ]*PRIVATE KEY-----")


def files(tree):
    return [path for path in sorted(tree.rglob("*")) if path.is_file() and not path.is_symlink()]


def _check_elf_loader_paths(library):
    dynamic = subprocess.check_output(["readelf", "--dynamic", str(library)], text=True)
    if re.search(r"\((?:RPATH|RUNPATH)\)", dynamic):
        raise SystemExit(f"SDK library must not have a loader search path: {library}")
    entries = re.findall(r"\((NEEDED|SONAME)\).*\[([^\]]*)\]", dynamic)
    if any("/" in name or "\\" in name for _kind, name in entries):
        raise SystemExit(f"SDK library has a path-based loader dependency: {library}")
    if [name for kind, name in entries if kind == "SONAME"] != [SLOT.name]:
        raise SystemExit(f"SDK library has an unexpected loader name: {library}")


def inspect(tree, *local_paths, verified_library_sha256=""):
    """Check private content; skip duplicate path scans only for verified SDK bytes."""
    if verified_library_sha256 and not re.fullmatch(r"[0-9a-f]{64}", verified_library_sha256):
        raise SystemExit("Invalid verified SDK library digest")
    library, canonical_data, canonical_digest = tree / SLOT, None, ""
    check_canonical = False
    paths = [CHECKOUT, *local_paths]
    if (tree / "BUILD.json").is_file() and library.is_file():
        if library.is_symlink():
            raise SystemExit(f"The canonical SDK library must be a regular file: {library}")
        canonical_data = library.read_bytes()
        canonical_digest = hashlib.sha256(canonical_data).hexdigest()
        expected = json.loads((tree / "BUILD.json").read_text())["target"]["library_sha256"]
        if canonical_digest != expected or (verified_library_sha256 and canonical_digest != verified_library_sha256):
            raise SystemExit(f"Canonical SDK library checksum mismatch: {library}")
        check_canonical = not verified_library_sha256
        if check_canonical and sys.platform == "linux":
            _check_elf_loader_paths(library)
        verified_library_sha256 = canonical_digest
        # These are build locations, not the public virtual source paths.
        for name in ("CARGO_HOME", "CARGO_TARGET_DIR", "ZIG_GLOBAL_CACHE_DIR",
                     "GHOSTTY_SOURCE_DIR", "GHOSTTY_ZIG_SYSTEM_DIR", "RUSTUP_HOME"):
            value = os.environ.get(name)
            if value and value not in ("/cargo", "/terminal-engine", "/rustc"):
                paths.append(Path(value))
    forbidden = []
    for path in paths:
        local = os.fsencode(path)
        # A short checkout such as /work is not the directory /workspace or worker.rs.
        pattern = re.compile(re.escape(local) + rb"(?=$|[/\\\x00\s\"'`:=,;<>(){}\[\]])")
        forbidden.append((local, pattern))
    for path in sorted(tree.rglob("*")):
        name = path.relative_to(tree)
        if CACHES.intersection(name.parts):
            raise SystemExit(f"Cache in SDK files: {path}")
        if path.is_symlink():
            target = os.readlink(path)
            resolved = Path(os.path.normpath(path.parent / target))
            if os.path.isabs(target) or not resolved.is_relative_to(tree):
                raise SystemExit(f"Link leaves the SDK files: {path} -> {target}")
        elif path.is_file():
            if path.name in SECRET_NAMES or path.suffix in SECRET_SUFFIXES:
                raise SystemExit(f"Possible secret in SDK files: {path}")
            data = canonical_data if path == library and canonical_data is not None else path.read_bytes()
            if PRIVATE_KEY.search(data):
                raise SystemExit(f"Private key in SDK files: {path}")
            if verified_library_sha256 and data.startswith(b"\x7fELF"):
                digest = canonical_digest if path == library and canonical_data is not None else hashlib.sha256(data).hexdigest()
                if digest == verified_library_sha256 and not (path == library and check_canonical):
                    continue
            for local, pattern in forbidden:
                if pattern.search(data):
                    raise SystemExit(f"{path} contains the local path {os.fsdecode(local)}")
    return verified_library_sha256


def require_client(client):
    for name in CLIENT_FILES:
        if not (client / name).is_file():
            raise SystemExit(f"Incomplete SDK client: missing {client / name}")


def seal(output):
    """Move OUTPUT/build/client to OUTPUT/client and delete everything else that built it."""
    output = output.resolve()
    build, client = output / "build", output / "client"
    require_client(build / "client")
    os.rename(build / "client", client)
    shutil.rmtree(build)
    # Linkers and Go record the build directory. Keep the length, so that no
    # offset changes. A runtime search path then stays inside the client.
    local = os.fsencode(build)
    neutral = b"$ORIGIN".ljust(len(local), b"/")
    for path in files(client):
        data = path.read_bytes()
        if data.startswith(b"\x7fELF") and local in data:
            path.write_bytes(data.replace(local, neutral))
    inspect(client, output, verified_library_sha256=os.environ.get("TE_SDK_VERIFIED_LIBRARY_SHA256", ""))


def checksums(tree):
    lines = []
    for path in files(tree):
        name = path.relative_to(tree).as_posix()
        if name != "SHA256SUMS":
            with path.open("rb") as stream:
                lines.append(f"{hashlib.file_digest(stream, 'sha256').hexdigest()}  {name}\n")
    return "".join(lines)


def host():
    return f"{sys.platform}-{platform.machine()}"


def glibc():
    # The result is, for example, "glibc 2.39".
    return os.confstr("CS_GNU_LIBC_VERSION").split()[1]


def sidecar(archive):
    return archive.with_name(archive.name + ".sha256")


def normalize(info):
    info.uid = info.gid = info.mtime = 0
    info.uname = info.gname = ""
    return info


def tested_wheel(sdk, directory):
    """Validate the exact wheel that the installed Python client exercised."""
    from native_package import sha256
    from packaging.utils import parse_wheel_filename
    from packaging.version import Version

    wheels = list(directory.glob("*.whl"))
    if len(wheels) != 1:
        raise SystemExit(f"Expected one tested Python wheel in {directory}")
    wheel = wheels[0]
    if sidecar(wheel).read_text() != f"{sha256(wheel)}  {wheel.name}\n":
        raise SystemExit("Tested Python wheel checksum mismatch")
    record = json.loads((sdk / "BUILD.json").read_text())
    name, version, _build, tags = parse_wheel_filename(wheel.name)
    if (name != "terminal-engine-bindings"
            or version != Version(record["version"] + "+directory")
            or {str(tag) for tag in tags} != {"py3-none-linux_x86_64"}):
        raise SystemExit("Tested Python wheel has a different package identity or target")
    with zipfile.ZipFile(wheel) as archive:
        build = json.loads(archive.read("terminal_engine_bindings/_build.json"))
        expected = {"engine_version": record["version"], "features": record["features"],
                    "target": record["target"], "source": record["source"],
                    "variant": "directory", "version": str(version)}
        if any(build.get(key) != value for key, value in expected.items()):
            raise SystemExit("Tested Python wheel does not match the tested SDK")
        library = archive.read("terminal_engine_bindings/libterminal_engine_bindings.so")
        if hashlib.sha256(library).hexdigest() != record["target"]["library_sha256"]:
            raise SystemExit("Tested Python wheel contains a different native library")
    return wheel


def upgrade_policy(sdk, output, first=None, latest=None, required=False, bootstrap=False):
    """Record independently preserved release inputs only after their replay passes."""
    from native_package import sdk_is_stable
    from release_versions import parse_version

    policy = json.loads((CHECKOUT / "crates/c/abi-policy.json").read_text())
    candidate = json.loads((sdk / "BUILD.json").read_text())
    version = parse_version(candidate["version"])
    stable = sdk_is_stable(candidate["version"])
    if bool(first) != bool(latest):
        raise SystemExit("Supply both the first and latest stable SDK baselines")
    if bootstrap and (not required or not stable or first):
        raise SystemExit("Bootstrap requires the first stable release and no stable baselines")
    if required and stable and not first and not bootstrap:
        raise SystemExit("A stable release requires first/latest baselines or explicit initial bootstrap")
    evidence = {"schema": 1, "required": required, "bootstrap": bootstrap, "baselines": {}}
    versions = []
    for role, tree in (("first", first), ("latest", latest)):
        if tree is None:
            continue
        info = json.loads((tree / "baseline.json").read_text())
        record = json.loads((tree / "sdk/BUILD.json").read_text())
        previous = parse_version(record["version"])
        source = record["source"]
        if (not sdk_is_stable(record["version"])
                or previous[:3] >= version[:3]
                or record["features"] != policy["features"]
                or record["target"]["os"] != "linux"
                or record["target"]["architecture"] != "x86_64"
                or info["languages"] != list(LANGUAGES)
                or not (tree / "sdk/examples/abi-contract.c").is_file()
                or not source or source["dirty"] is not False
                or not re.fullmatch(r"[0-9a-f]{40}", source["commit"])
                or source["commit"] == (candidate["source"] or {}).get("commit")):
            raise SystemExit(f"The {role} baseline is not an independent earlier stable SDK")
        versions.append(previous[:3])
        evidence["baselines"][role] = {
            "version": record["version"], "commit": source["commit"],
            "files_sha256": hashlib.sha256((tree / "SHA256SUMS").read_bytes()).hexdigest(),
        }
    if versions and versions[0] > versions[1]:
        raise SystemExit("The first stable SDK baseline is newer than the latest baseline")
    output.write_text(json.dumps(evidence, indent=2) + "\n")


def swift_runtime_requirements(client):
    """Record the saved binaries' loader requirements, not this host's Swift version."""
    requirements = {}
    for path in files(client / "bin"):
        with path.open("rb") as stream:
            if stream.read(4) != b"\x7fELF":
                continue
        dynamic = subprocess.check_output(["readelf", "-d", str(path)], text=True)
        requirements[path.relative_to(client).as_posix()] = {
            "libraries": re.findall(r"\(NEEDED\).*Shared library: \[([^\]]+)\]", dynamic),
            "search_paths": [entry for paths in re.findall(
                r"\((?:RUNPATH|RPATH)\).*Library (?:runpath|rpath): \[([^\]]*)\]", dynamic)
                for entry in paths.split(":")],
        }
    return requirements

def save(sdk, checks, output, languages):
    output = Path(os.path.abspath(output))
    for path in (output, sidecar(output)):
        if os.path.lexists(path):
            raise SystemExit(f"Refusing to replace a saved baseline: {path}")
    verified_library_sha256 = inspect(
        sdk, checks, verified_library_sha256=os.environ.get("TE_SDK_VERIFIED_LIBRARY_SHA256", ""))
    pkgconfig = (sdk / "lib/pkgconfig/terminal-engine.pc").read_text()
    version = re.search(r"^Version:\s*(\S+)\s*$", pkgconfig, re.MULTILINE)[1]
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".sdk-baseline.", dir=output.parent) as temporary:
        stage = Path(temporary)
        tree = stage / NAME
        shutil.copytree(sdk, tree / "sdk", symlinks=True)
        for language in languages:
            client = checks / language / "client"
            require_client(client)
            inspect(client, checks, verified_library_sha256=verified_library_sha256)
            # Replay replaces this library; do not copy it into every staged client.
            library = client / SLOT
            if not library.is_file() and not library.is_symlink():
                raise SystemExit(f"Missing SDK client library: {library}")
            shutil.copytree(
                client, tree / "clients" / language, symlinks=True,
                ignore=lambda directory, _names: (
                    (SLOT.name,) if Path(directory) == library.parent else ()
                ),
            )
        wheel = tested_wheel(sdk, checks / "python/wheels")
        from native_distributions import LANGUAGES as DISTRIBUTIONS, tested_package
        from native_package import write_checksum
        record = json.loads((sdk / "BUILD.json").read_text())
        for language in DISTRIBUTIONS:
            package = tested_package(checks / language / "packages", language, record)
            packages = tree / "packages" / language
            packages.mkdir(parents=True)
            preserved = packages / package.name
            shutil.copyfile(package, preserved)
            write_checksum(preserved)
        wheels = tree / "wheels/python"
        wheels.mkdir(parents=True)
        for path in (wheel, sidecar(wheel)):
            shutil.copyfile(path, wheels / path.name)
        shutil.copyfile(checks / "upgrade-baselines.json", tree / "upgrade-baselines.json")
        (tree / "baseline.json").write_text(json.dumps({
            "format": FORMAT, "host": host(), "glibc": glibc(),
            "version": version, "languages": sorted(languages),
            "source": json.loads((sdk / "BUILD.json").read_text())["source"],
            "runtime_requirements": {
                "swift": swift_runtime_requirements(tree / "clients/swift"),
            },
        }, indent=2) + "\n")
        (tree / "SHA256SUMS").write_text(checksums(tree))
        archive = stage / output.name
        with archive.open("wb") as raw:
            with gzip.GzipFile(filename="", mode="wb", compresslevel=1, fileobj=raw, mtime=0) as packed:
                with tarfile.open(fileobj=packed, mode="w|", format=tarfile.PAX_FORMAT) as tar:
                    for path in [tree, *sorted(tree.rglob("*"))]:
                        tar.add(path, path.relative_to(stage), recursive=False, filter=normalize)
        with archive.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        line = f"{digest}  {output.name}\n"
        sidecar(archive).write_text(line)
        # An archive at its final path always has its checksum.
        os.replace(sidecar(archive), sidecar(output))
        os.replace(archive, output)
    print(line, end="")


def open_baseline(archive, destination):
    """Verify ARCHIVE, extract it to the new DESTINATION and print the baseline directory."""
    if not archive.is_file() or not sidecar(archive).is_file():
        raise SystemExit(f"A baseline needs both {archive} and {sidecar(archive)}")
    fields = sidecar(archive).read_text().split()
    with archive.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    if fields != [digest, archive.name]:
        raise SystemExit(f"Baseline checksum mismatch: {archive}")
    destination.mkdir()
    with tarfile.open(archive, "r:gz") as tar:
        tar.extractall(destination, filter="data")
    tree = destination / NAME
    if not (tree / "baseline.json").is_file():
        raise SystemExit(
            f"{archive} has no saved language clients. For a plain C SDK archive, extract it "
            "and use crates/c/run-proof.sh --baseline."
        )
    info = json.loads((tree / "baseline.json").read_text())
    if info["format"] != FORMAT:
        raise SystemExit(f"Unsupported baseline format {info['format']}; expected {FORMAT}")
    if info["host"] != host():
        raise SystemExit(f"Baseline clients need {info['host']}, not {host()}")
    if tuple(map(int, glibc().split("."))) < tuple(map(int, info["glibc"].split("."))):
        raise SystemExit(f"Baseline clients need glibc {info['glibc']} or newer, not {glibc()}")
    if checksums(tree) != (tree / "SHA256SUMS").read_text():
        raise SystemExit(f"Baseline files do not match SHA256SUMS: {archive}")
    saved = sorted(path.name for path in (tree / "clients").iterdir())
    if not saved or saved != info["languages"]:
        raise SystemExit(f"Baseline clients do not match its languages: {saved}")
    for language in saved:
        require_client(tree / "clients" / language)
    return tree


def export_sdk(archive, sdk, destination, commit, baseline):
    """Copy the unchanged tested SDK, never its compiled language clients."""
    sys.dont_write_bytecode = True
    sys.path.insert(0, str(CHECKOUT / "scripts"))
    from native_package import GLIBC_LIMIT, sdk_archive_name, sdk_is_stable, sdk_record, sha256
    from release_versions import parse_version

    record = sdk_record(sdk)
    parse_version(record["version"])
    name = sdk_archive_name(record["version"]).removesuffix(".tar.gz")
    if archive.name != name + ".tar.gz":
        raise SystemExit("The tested SDK must keep its canonical archive name")
    target, source = record["target"], record["source"]
    if (record["schema"] != 1 or record["name"] != "terminal-engine-c"
            or record["features"] != ["local", "remote", "device", "directory"]
            or target["os"] != "linux" or target["architecture"] != "x86_64"
            or not target["minimum_glibc"]
            or tuple(map(int, target["minimum_glibc"].split("."))) > tuple(map(int, GLIBC_LIMIT.split(".")))
            or not re.fullmatch(r"[0-9a-f]{40}", commit)
            or not source or source["commit"] != commit or source["dirty"] is not False
            or source["profile"] != "release"
            or source["settings"].get("TE_SDK_COMPAT_BUILD", "0") != "0"):
        raise SystemExit("SDK build metadata does not identify the tested release source and target")
    inspect(sdk)
    required = {"include", "lib", "examples", "bin", "schema.json", "BUILD.json",
                "LICENSE-MIT", "LICENSE-APACHE", "notices", "SHA256SUMS"}
    if {path.name for path in sdk.iterdir()} != required:
        raise SystemExit("Unexpected SDK contents; language clients must not be distributed")
    for license in ("LICENSE-MIT", "LICENSE-APACHE"):
        if (sdk / license).read_bytes() != (CHECKOUT / license).read_bytes():
            raise SystemExit(f"SDK project license differs: {license}")
    notices = sdk / "notices"
    inventory = json.loads((notices / "license-inventory.json").read_text())
    if (inventory["schema"] != 2 or inventory["version"] != record["version"]
            or inventory["features"] != record["features"]
            or inventory["target"] != "x86_64-unknown-linux-gnu"
            or not all(inventory[key] for key in ("cargo", "native", "rust"))
            or not (notices / "REDISTRIBUTION.txt").is_file()):
        raise SystemExit("SDK license inventory does not match its build metadata")
    notice_files = [*inventory["rust"], *(name for group in ("cargo", "native")
                    for component in inventory[group] for name in component["notices"])]
    for relative in notice_files:
        path = notices / relative
        if not path.resolve().is_relative_to(notices.resolve()) or not path.is_file() or not path.stat().st_size:
            raise SystemExit(f"Missing SDK component notice: {relative}")
    payload = {path.relative_to(sdk).as_posix(): path for path in sdk.rglob("*") if path.is_file()}
    digests = {relative: sha256(path) for relative, path in sorted(payload.items())}
    sums = "".join(f"{digest}  {relative}\n" for relative, digest in digests.items()
                   if relative != "SHA256SUMS")
    if (sdk / "SHA256SUMS").read_text() != sums:
        raise SystemExit("Tested SDK files do not match SHA256SUMS")
    if sidecar(archive).read_text() != f"{sha256(archive)}  {archive.name}\n":
        raise SystemExit("Tested SDK archive checksum mismatch")
    expected = {name, *(f"{name}/{path.relative_to(sdk).as_posix()}" for path in sdk.rglob("*"))}
    with tarfile.open(archive, "r:gz") as tar:
        members = tar.getmembers()
        if len(members) != len(expected) or {member.name for member in members} != expected:
            raise SystemExit("SDK archive members differ from the tested SDK")
        for member in members:
            path = sdk / Path(member.name).relative_to(name)
            if member.issym() and path.is_symlink() and member.linkname == os.readlink(path):
                continue
            if member.isdir() and path.is_dir() and not path.is_symlink():
                continue
            if member.isfile() and path.is_file() and not path.is_symlink():
                with tar.extractfile(member) as stream:
                    if hashlib.file_digest(stream, "sha256").hexdigest() == digests[path.relative_to(sdk).as_posix()]:
                        continue
            raise SystemExit(f"SDK archive differs from the tested SDK: {member.name}")
    with tempfile.TemporaryDirectory(prefix="sdk-release-baseline.") as temporary:
        saved = open_baseline(baseline, Path(temporary) / "saved")
        original = saved / "sdk"
        if checksums(original) != checksums(sdk):
            raise SystemExit("Release SDK differs from the preserved seven-client baseline")
        # checksums() excludes links; compare their identities separately.
        links = lambda tree: {p.relative_to(tree).as_posix(): os.readlink(p)
                              for p in tree.rglob("*") if p.is_symlink()}
        if links(original) != links(sdk):
            raise SystemExit("Release SDK links differ from the preserved baseline")
        upgrades = json.loads((saved / "upgrade-baselines.json").read_text())
        if (sdk_is_stable(record["version"])
                and (upgrades["required"] is not True
                     or (not upgrades["bootstrap"] and set(upgrades["baselines"]) != {"first", "latest"}))):
            raise SystemExit("Stable SDK export requires preserved cross-release evidence")
        wheel = tested_wheel(sdk, saved / "wheels/python")
        from native_distributions import LANGUAGES as DISTRIBUTIONS, package_name, validate_package
        from native_package import write_checksum
        packages = []
        for language in DISTRIBUTIONS:
            directory = saved / "packages" / language
            package = directory / package_name(language, record["version"])
            if {path.name for path in directory.iterdir()} != {package.name, sidecar(package).name}:
                raise SystemExit(f"Unexpected saved {language} package contents")
            validate_package(package, language, record)
            if sidecar(package).read_text() != f"{sha256(package)}  {package.name}\n":
                raise SystemExit(f"Saved {language} package checksum mismatch")
            packages.append(package)
        destination.mkdir()
        for path in (archive, sidecar(archive), wheel, sidecar(wheel)):
            shutil.copyfile(path, destination / path.name)
        for package in packages:
            preserved = destination / package.name
            shutil.copyfile(package, preserved)
            write_checksum(preserved)
    print(destination / archive.name)


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    command = commands.add_parser("inspect-sdk", help="check canonical SDK privacy and print its verified library digest")
    command.add_argument("sdk", type=Path)
    command.add_argument("local_paths", nargs="*", type=Path)
    command = commands.add_parser("seal", help="make OUTPUT/build/client independent of its build")
    command.add_argument("output", type=Path)
    command = commands.add_parser("save", help="write ARCHIVE from checked clients")
    command.add_argument("sdk", type=Path)
    command.add_argument("checks", type=Path, help="directory with LANGUAGE/client directories")
    command.add_argument("archive", type=Path)
    command.add_argument("languages", nargs="+")
    command = commands.add_parser("open", help="verify and extract ARCHIVE")
    command.add_argument("archive", type=Path)
    command.add_argument("destination", type=Path)
    command = commands.add_parser("upgrade-policy", help="validate preserved release baseline identities")
    command.add_argument("sdk", type=Path)
    command.add_argument("output", type=Path)
    command.add_argument("--first", type=Path)
    command.add_argument("--latest", type=Path)
    command.add_argument("--required", action="store_true")
    command.add_argument("--bootstrap", action="store_true")
    command = commands.add_parser("export-sdk", help="copy the exact tested Linux SDK for release signing")
    command.add_argument("archive", type=Path)
    command.add_argument("sdk", type=Path)
    command.add_argument("destination", type=Path)
    command.add_argument("commit")
    command.add_argument("--baseline", type=Path, required=True)
    args = parser.parse_args()
    if args.command == "seal":
        seal(args.output)
    elif args.command == "inspect-sdk":
        digest = inspect(args.sdk.resolve(), *args.local_paths)
        if not digest:
            raise SystemExit("SDK privacy inspection requires BUILD.json and its canonical library")
        print(digest)
    elif args.command == "save":
        save(args.sdk.resolve(), args.checks.resolve(), args.archive, args.languages)
    elif args.command == "upgrade-policy":
        upgrade_policy(args.sdk, args.output, args.first, args.latest, args.required, args.bootstrap)
    elif args.command == "export-sdk":
        export_sdk(args.archive, args.sdk.resolve(), args.destination, args.commit, args.baseline)
    else:
        print(open_baseline(args.archive, args.destination))


if __name__ == "__main__":
    main()
