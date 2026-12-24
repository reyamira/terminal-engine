#!/usr/bin/env python3
"""Package the publishable crates and check them as an independent registry consumer.

`contents OUTPUT` writes each crate without its commit record, and the registry index of these crates.
`archives CONTENTS COMMIT OUTPUT` writes the exact crates of COMMIT. Their contents must equal CONTENTS.
`consumer CONTENTS WORK` builds and runs an independent project from a local registry of CONTENTS.
`preflight` checks publication with read-only registry access.
`assemble [WORK]` packages the crates and creates that registry and project, without a build.

Only the commit record of a crate changes with each commit. The slow consumer check therefore uses the
contents, and `archives` proves that the released crates have the same ones.
No command uploads a crate. All commands other than `preflight` stay offline. No credentials are needed.
Inside release checks, scripts/release_checks.py declares the inputs of each command.
"""

import argparse
from dataclasses import dataclass
import gzip
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib

sys.dont_write_bytecode = True
from release_versions import ROOT, parse_version

CRATES_IO = "https://github.com/rust-lang/crates.io-index"
COMMIT_RECORD = ".cargo_vcs_info.json"
INDEX = "index.json"  # Beside the crates: registry index path -> index record.
FIXTURE = ROOT / "scripts/fixtures/registry-consumer"
NATIVE_PINS = ROOT / "crates/native/libghostty-vt-sys/native/inputs.rs"


def publish_archives(paths, version, commit, *, state_directory, guard, read_only=False):
    """Load publication orchestration only for an explicit publication, never for isolated consumers."""
    from crate_publication import publish_archives as publish
    return publish(paths, version, commit, state_directory=state_directory, guard=guard, read_only=read_only)


@dataclass(frozen=True)
class Crate:
    archive: Path
    index: str  # Path below the registry index.
    record: dict


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def run(*args, cwd=ROOT, offline=True, target=None, capture=False):
    print("+ " + shlex.join(map(str, args)), file=sys.stderr, flush=True)
    # An offline Cargo command cannot invoke a credential provider or fetch Rust inputs.
    env = {**os.environ, "CARGO_NET_OFFLINE": "true" if offline else "false"}
    if target:
        env["CARGO_TARGET_DIR"] = str(target)
    return subprocess.run(args, cwd=cwd, env=env, check=True, stdout=subprocess.PIPE if capture else None).stdout


def publishable(root=ROOT):
    """Return Cargo's metadata of each publishable crate. Reject mixed versions and inexact sibling pins."""
    metadata = json.loads(run("cargo", "metadata", "--offline", "--locked", "--no-deps", "--format-version", "1",
                              capture=True, cwd=root))
    members = [package for package in metadata["packages"] if package["id"] in metadata["workspace_members"]]
    versions = {package["version"] for package in members}
    if len(versions) != 1:
        raise ValueError("Workspace packages must share one release version")
    version = versions.pop()
    parse_version(version)
    packages = [package for package in members if package["publish"] != []]
    if not packages:
        raise ValueError("No publishable packages")
    names, published = ({package["name"] for package in group} for group in (members, packages))
    for package in members:
        for dep in package["dependencies"]:
            # A development dependency can be an unpublished sibling.
            siblings = published if package in packages and dep["kind"] != "dev" else names
            if dep.get("path") and (dep["name"] not in siblings or dep["req"] != "=" + version):
                raise ValueError(f"{package['name']}: {dep['name']} must be a workspace sibling pinned to ={version}")
    for package in packages:
        if not all(package.get(field) for field in ("description", "repository", "license", "rust_version")):
            raise ValueError(f"{package['name']}: missing release metadata")
    return packages


def selection(packages):
    return [part for package in packages for part in ("-p", package["name"])]


def package(target, root=ROOT):
    """Package ROOT below TARGET, a new directory. Check each crate against its registry record."""
    packages = publishable(root)
    # Cargo's multi-package staging registry resolves unpublished sibling versions.
    run("cargo", "package", "--offline", "--locked", "--allow-dirty", "--no-verify", *selection(packages),
        target=target, cwd=root)
    names = {package["name"] for package in packages}
    index = target / "package/tmp-registry/index"
    if not index.is_dir():
        raise ValueError("Unsupported Cargo package layout: expected package/tmp-registry/index")
    crates = []
    for package in packages:
        name, version = package["name"], package["version"]
        archive = target / "package" / f"{name}-{version}.crate"
        records = list(index.rglob(name))
        if len(records) != 1:
            raise ValueError(f"Unsupported Cargo registry layout: expected one index record for {name}")
        try:
            record = json.loads(records[0].read_text())
            if (record["name"] != name or record["vers"] != version or record["cksum"] != sha256(archive)
                    or record.get("v", 1) not in (1, 2) or not isinstance(record["deps"], list)
                    or not isinstance(record["features"], dict) or record.get("links") != package.get("links")):
                raise ValueError("index metadata does not match the packaged crate")
            for dep in record["deps"]:
                sibling = (dep.get("package") or dep["name"]) in names
                dep["registry"] = None if sibling else dep.get("registry") or CRATES_IO
        except (KeyError, TypeError, ValueError) as error:
            raise ValueError(f"Unsupported Cargo registry format for {name}: {error}") from error
        crates.append(Crate(archive, records[0].relative_to(index).as_posix(), record))
    return crates


def remove_commit(source, destination):
    """Copy a crate without its commit record. The same source files always give the same entries."""
    with (tarfile.open(source, "r:gz") as crate, gzip.GzipFile(destination, "wb", mtime=0) as stream,
          tarfile.open(fileobj=stream, mode="w", format=tarfile.GNU_FORMAT) as output):
        for entry in crate:
            if entry.name.partition("/")[2] != COMMIT_RECORD:
                output.addfile(entry, crate.extractfile(entry))


def crate_files(path, siblings):
    """Return the files of a crate except those parts that change with the commit alone."""
    files, commit = {}, None
    with tarfile.open(path, "r:gz") as crate:
        for entry in crate:
            if not entry.isfile() or entry.name in files:
                raise ValueError(f"{path.name}: unexpected archive entry {entry.name}")
            content = crate.extractfile(entry).read()
            name = entry.name.partition("/")[2]
            if name == COMMIT_RECORD:
                commit = json.loads(content)["git"]["sha1"]
                continue
            if name == "Cargo.lock":
                # The lockfile has the checksums of the sibling crates, which contain the commit.
                content = tomllib.loads(content.decode())
                for locked in content["package"]:
                    if locked["name"] in siblings:
                        locked.pop("checksum", None)
            files[entry.name] = (entry.mode, content)
    return files, commit


def contents(output):
    output.mkdir(parents=True, exist_ok=True)
    records = {}
    with tempfile.TemporaryDirectory() as temporary:
        for crate in package(Path(temporary)):
            path = output / crate.archive.name
            remove_commit(crate.archive, path)
            records[crate.index] = {**crate.record, "cksum": sha256(path)}
    (output / INDEX).write_text(json.dumps(records, indent=2) + "\n")


def require_same_contents(crate, checked, siblings, commit):
    """Accept a crate of COMMIT only if the consumer check used the same files and registry record."""
    archive = crate.archive
    files, recorded = crate_files(archive, siblings)
    if recorded != commit:
        raise ValueError(f"{archive.name}: packaged at {recorded}, not at {commit}")
    if files != crate_files(checked / archive.name, siblings)[0]:
        raise ValueError(f"{archive.name}: the files differ from the checked contents")
    record = json.loads((checked / INDEX).read_text())[crate.index]
    if {**crate.record, "cksum": None} != {**record, "cksum": None}:
        raise ValueError(f"{archive.name}: the registry record differs from the checked contents")


def archives(checked, commit, output):
    output.mkdir(parents=True, exist_ok=True)
    checksums = []
    with tempfile.TemporaryDirectory() as temporary:
        crates = package(Path(temporary))
        siblings = {crate.record["name"] for crate in crates}
        for crate in crates:
            require_same_contents(crate, checked, siblings, commit)
            shutil.copyfile(crate.archive, output / crate.archive.name)
            checksums.append(f"{crate.record['cksum']}  {crate.archive.name}\n")
    (output / "SHA256SUMS").write_text("".join(checksums))


def create_consumer(checked, work):
    """Create a local registry of the checked contents and a project that uses only that registry."""
    records = json.loads((checked / INDEX).read_text())
    versions = {record["vers"] for record in records.values()}
    if len(versions) != 1:
        raise ValueError("The crates must share one release version")
    # Registry versions are immutable. Changed crates need a new source identity.
    identity = hashlib.sha256(json.dumps(records, sort_keys=True).encode()).hexdigest()[:16]
    registry = work.resolve() / "local-registry" / identity
    index = registry / "index"
    index.mkdir(parents=True, exist_ok=True)
    (index / "config.json").write_text(json.dumps({"dl": "", "api": None}))
    for name, record in records.items():
        crate = f"{record['name']}-{record['vers']}.crate"
        if sha256(checked / crate) != record["cksum"]:
            raise ValueError(f"{crate}: checksum mismatch")
        shutil.copyfile(checked / crate, registry / crate)
        path = index / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(record) + "\n")
    consumer = work.resolve() / "consumer"
    shutil.rmtree(consumer, ignore_errors=True)
    (consumer / ".cargo").mkdir(parents=True)
    (consumer / "src").mkdir()
    # A source replacement supplies this registry without a network service or Git index.
    uri = json.dumps(index.as_uri())
    (consumer / ".cargo/config.toml").write_text(f"""[registries.prepared]
index = {uri}
[source.prepared]
registry = {uri}
replace-with = "prepared-archives"
[source.prepared-archives]
local-registry = {json.dumps(str(registry))}
[net]
offline = true
""")
    (consumer / "Cargo.toml").write_text(
        (FIXTURE / "Cargo.toml.in").read_text().replace("@VERSION@", versions.pop()))
    shutil.copyfile(FIXTURE / "main.rs", consumer / "src/main.rs")
    # Seed the dependency versions. Cargo changes only source identities and the consumer entry.
    shutil.copyfile(ROOT / "Cargo.lock", consumer / "Cargo.lock")
    return consumer


def require_native_inputs():
    """Stop before a long build if the native inputs differ from the pinned ones."""
    if os.environ.get("GHOSTTY_SOURCE_DIR"):
        raise ValueError("Unset GHOSTTY_SOURCE_DIR for the archive check")
    source, dependencies = (Path(os.environ.get(name, "")) for name in ("GHOSTTY_SOURCE_ARCHIVE", "GHOSTTY_ZIG_SYSTEM_DIR"))
    if not source.is_file() or not dependencies.is_dir() or not dependencies.is_absolute():
        raise ValueError("Set GHOSTTY_SOURCE_ARCHIVE to the pinned archive and GHOSTTY_ZIG_SYSTEM_DIR to the "
                         "absolute path of the Zig package store")
    pins = NATIVE_PINS.read_text()
    checksum, version = (re.search(rf'^pub const {name}: &str = "([^"]*)";', pins, re.MULTILINE)[1]
                         for name in ("ARCHIVE_SHA256", "ZIG_VERSION"))
    if sha256(source) != checksum:
        raise ValueError("Ghostty archive checksum mismatch")
    zig = os.environ.get("ZIG") or "zig"
    if subprocess.check_output([zig, "version"], text=True).strip() != version:
        raise ValueError(f"Select pinned Zig {version} with ZIG")


def consumer(checked, work):
    require_native_inputs()
    project, target = create_consumer(checked, work), work.resolve() / "target"
    # The first command completes the lockfile. The builds then require it unchanged.
    run("cargo", "metadata", "--offline", "--all-features", "--format-version", "1", cwd=project, capture=True)
    run("cargo", "run", "--offline", "--locked", "--release", cwd=project, target=target)
    run("cargo", "check", "--offline", "--locked", "--release", "--all-features", cwd=project, target=target)


def preflight():
    with tempfile.TemporaryDirectory() as target:
        run("cargo", "publish", "--dry-run", "--locked", "--allow-dirty", "--no-verify", *selection(publishable()),
            offline=False, target=target)


def assemble(work):
    checked = work / "contents"
    shutil.rmtree(checked, ignore_errors=True)
    contents(checked)
    print(f"Created an independent consumer of the packaged crates: {create_consumer(checked, work)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("contents").add_argument("output", type=Path)
    command = commands.add_parser("archives")
    command.add_argument("contents", type=Path)
    command.add_argument("commit")
    command.add_argument("output", type=Path)
    command = commands.add_parser("consumer")
    command.add_argument("contents", type=Path)
    command.add_argument("work", type=Path)
    commands.add_parser("preflight")
    commands.add_parser("assemble").add_argument("work", type=Path, nargs="?", default=ROOT / "target/registry")
    args = parser.parse_args()
    try:
        if args.command == "contents":
            contents(args.output)
        elif args.command == "archives":
            archives(args.contents, args.commit, args.output)
        elif args.command == "consumer":
            consumer(args.contents, args.work)
        elif args.command == "preflight":
            preflight()
        else:
            assemble(args.work)
    except (OSError, KeyError, TypeError, ValueError, tarfile.TarError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Registry packages failed: {error}\n")


if __name__ == "__main__":
    main()
