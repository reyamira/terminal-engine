#!/usr/bin/env python3
"""Stage accepted private native baselines and validate local native outputs."""
import argparse
import fcntl
import hashlib
import json
import os
import posixpath
from pathlib import Path, PurePosixPath
import re
import shutil
import sys
import tarfile
import tomllib
import tempfile

sys.dont_write_bytecode = True
from products import CLIENTS, DISTRIBUTIONS, package_name
from release_versions import parse_version
from local_release_state import private_directory, save, save_bytes, sync_directory

REPOSITORY = "reyamira/terminal-engine"
TARGET = "linux-x86_64-glibc"
LANGUAGES = list(CLIENTS)
DEFAULT_INDEX = Path.home() / ".local/state/terminal-engine/release-records/stable-baselines.json"


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def _selection(index=None):
    index = Path(index or os.environ.get("TE_STABLE_BASELINE_INDEX", DEFAULT_INDEX)).expanduser().absolute()
    if index.is_symlink() or index.resolve(strict=True) != index:
        raise ValueError("The accepted baseline index must not use symlinks")
    record = json.loads(index.read_text())
    if record.get("schema") != 1 or record.get("repository") != REPOSITORY:
        raise ValueError("Invalid accepted native baseline index")
    selected = {}
    for role in ("first", "latest"):
        item = record["targets"][TARGET][role]
        version = parse_version(item["version"])
        if version[3] is not None or version[:3] < (1, 7, 0):
            raise ValueError(f"The accepted {role} baseline must be stable 1.7.0 or newer")
        if not re.fullmatch(r"[0-9a-f]{40}", item["commit"]) or not re.fullmatch(r"[0-9a-f]{64}", item["sha256"]):
            raise ValueError(f"Invalid accepted {role} baseline identity")
        paths = {}
        for key in ("archive", "sidecar"):
            relative = Path(item[key])
            if relative.is_absolute() or ".." in relative.parts:
                raise ValueError(f"The {role} baseline {key} must stay inside its private index directory")
            unresolved = index.parent / relative
            path = unresolved.resolve(strict=True)
            if unresolved.is_symlink() or unresolved.absolute() != path:
                raise ValueError(f"The {role} baseline {key} must not use symlinks")
            if not path.is_relative_to(index.parent) or not path.is_file():
                raise ValueError(f"The {role} baseline {key} leaves its private index directory")
            paths[key] = path
        if paths["sidecar"].read_text().split() != [item["sha256"], paths["archive"].name]:
            raise ValueError(f"The {role} baseline sidecar differs from its accepted digest")
        selected[role] = {**paths, **{key: item[key] for key in ("version", "commit", "sha256")}}
    if parse_version(selected["first"]["version"])[:3] > parse_version(selected["latest"]["version"])[:3]:
        raise ValueError("The first accepted native baseline is newer than the latest")
    return index, selected


def fingerprint(index=None):
    """Return accepted identities only after checking their independently pinned bytes."""
    index, selected = _selection(index)
    checked = {}
    result = {"schema": 1, "index_sha256": sha256(index)}
    for role, item in selected.items():
        archive = item["archive"]
        if archive not in checked:
            checked[archive] = sha256(archive)
        if checked[archive] != item["sha256"]:
            raise ValueError(f"The {role} baseline differs from its accepted digest")
        result[role] = {key: item[key] for key in ("version", "commit", "sha256")}
    return result


def prepare(private, index=None, *, version=None):
    """Copy accepted baselines only for an independent, newer candidate version."""
    _, selected = _selection(index)
    if version is None:
        manifest = Path(__file__).resolve().parents[1] / "crates/c/Cargo.toml"
        version = tomllib.loads(manifest.read_text())["package"]["version"]
    candidate = parse_version(version)
    for role, item in selected.items():
        if parse_version(item["version"])[:3] >= candidate[:3]:
            raise ValueError(f"The {role} baseline must precede candidate {version}; refusing a same-version rebuild")
    identity = fingerprint(index)
    private = Path(private)
    trusted = private / "trusted"
    if trusted.exists() or (private / "baseline-inputs.json").exists():
        raise ValueError("Refusing to replace staged private baseline inputs")
    private.mkdir(parents=True, exist_ok=True, mode=0o700)
    trusted.mkdir(mode=0o700)
    copies = {}
    for role, item in selected.items():
        directory = trusted / role
        directory.mkdir(mode=0o700)
        archive = directory / "baseline.tar.gz"
        expected = identity[role]["sha256"]
        if expected in copies:
            os.link(copies[expected], archive)
        else:
            shutil.copyfile(item["archive"], archive)
            if sha256(archive) != expected:
                raise ValueError(f"The {role} baseline changed while staging")
            copies[expected] = archive
        with tarfile.open(archive, "r|gz") as bundle:
            for member in bundle:
                if member.name == "terminal-engine-sdk-baseline/baseline.json" and member.isfile():
                    if member.size > 1024 * 1024:
                        raise ValueError("Accepted baseline metadata is too large")
                    baseline = json.load(bundle.extractfile(member))
                    break
            else:
                raise ValueError(f"The accepted {role} archive has no compiled-client baseline")
        if (baseline.get("format") != 1 or baseline.get("host") != "linux-x86_64"
                or baseline.get("languages") != LANGUAGES or baseline.get("glibc") != "2.39"
                or baseline.get("version") != item["version"]
                or baseline.get("source", {}).get("commit") != item["commit"]
                or baseline.get("source", {}).get("dirty") is not False):
            raise ValueError(f"The accepted {role} archive does not match its trusted index or Ubuntu target")
        archive.with_name(archive.name + ".sha256").write_text(f"{identity[role]['sha256']}  {archive.name}\n")
    (private / "baseline-inputs.json").write_text(json.dumps(identity, indent=2) + "\n")
    return identity


def _baseline_contents(archive):
    """Verify all saved files without extracting or executing private clients."""
    hashes, metadata, links, seen = {}, {}, {}, set()
    wanted = {"baseline.json", "sdk/BUILD.json", "upgrade-baselines.json", "SHA256SUMS"}
    with tarfile.open(archive, "r|gz") as bundle:
        for member in bundle:
            path = PurePosixPath(member.name)
            if (path.is_absolute() or ".." in path.parts or not path.parts
                    or path.parts[0] != "terminal-engine-sdk-baseline" or path.as_posix() in seen):
                raise ValueError("Unsafe or duplicate private baseline archive member")
            seen.add(path.as_posix())
            relative = path.relative_to("terminal-engine-sdk-baseline").as_posix()
            if member.isdir():
                continue
            if member.issym():
                target = PurePosixPath(member.linkname)
                # Client links can traverse parents to their own replacement-library slot.
                resolved = PurePosixPath(posixpath.normpath(str(path.parent / target)))
                if target.is_absolute() or not resolved.is_relative_to("terminal-engine-sdk-baseline"):
                    raise ValueError("Unsafe private baseline symbolic link")
                links[relative] = member.linkname
                continue
            if not member.isfile():
                raise ValueError("Unsupported private baseline archive member")
            with bundle.extractfile(member) as stream:
                if relative in wanted:
                    if member.size > 16 * 1024 * 1024:
                        raise ValueError("Private baseline metadata is too large")
                    data = stream.read()
                    metadata[relative] = data
                    digest = hashlib.sha256(data).hexdigest()
                else:
                    digest = hashlib.file_digest(stream, "sha256").hexdigest()
            if relative != "SHA256SUMS":
                hashes[relative] = digest
    checksums = "".join(f"{digest}  {name}\n" for name, digest in sorted(hashes.items()))
    if metadata.get("SHA256SUMS", b"").decode() != checksums:
        raise ValueError("Private baseline files differ from their internal checksums")
    return hashes, {name: json.loads(metadata[name]) for name in wanted - {"SHA256SUMS"}}, links


def validate_output(root, commit, version):
    """Bind the saved seven-client baseline to the exact sealed public packages."""
    root = Path(root)
    private, native = root / "private", root / "native"
    archive = private / "baseline.tar.gz"
    if archive.is_symlink() or not archive.is_file():
        raise ValueError("Missing private seven-client baseline")
    archive_digest = sha256(archive)
    if archive.with_name(archive.name + ".sha256").read_text() != f"{archive_digest}  {archive.name}\n":
        raise ValueError("Private candidate baseline checksum mismatch")
    hashes, records, links = _baseline_contents(archive)
    baseline, sdk, upgrades = (records[name] for name in ("baseline.json", "sdk/BUILD.json", "upgrade-baselines.json"))
    inputs = json.loads((private / "baseline-inputs.json").read_text())
    manifest = json.loads((native / "release-manifest.json").read_text())
    source = sdk["source"]
    if (baseline.get("format") != 1 or baseline.get("host") != "linux-x86_64"
            or baseline.get("glibc") != "2.39" or baseline.get("languages") != LANGUAGES
            or baseline.get("version") != version or baseline.get("source") != source
            or sdk.get("version") != version or source.get("commit") != commit or source.get("dirty") is not False
            or sdk.get("target") != manifest.get("target")):
        raise ValueError("Private candidate baseline has the wrong source, target, or language coverage")
    if (upgrades.get("required") is not True or upgrades.get("bootstrap") is not False
            or set(upgrades.get("baselines", {})) != {"first", "latest"}):
        raise ValueError("Private candidate baseline lacks stable upgrade evidence")
    compatibility = manifest.get("compatibility", {})
    if (compatibility.get("initial_stable_bootstrap") is not False
            or compatibility.get("baseline_sha256") != {role: inputs[role]["sha256"] for role in ("first", "latest")}):
        raise ValueError("Native manifest does not identify the accepted stable baselines")
    for role in ("first", "latest"):
        if (parse_version(inputs[role]["version"])[:3] >= parse_version(version)[:3]
                or inputs[role]["commit"] == commit):
            raise ValueError(f"The {role} baseline is not an independent earlier stable SDK")
        evidence = upgrades["baselines"][role]
        if any(evidence.get(key) != inputs[role][key] for key in ("version", "commit")):
            raise ValueError(f"Private upgrade evidence does not match the accepted {role} baseline")
        staged = private / "trusted" / role / "baseline.tar.gz"
        if staged.is_symlink() or sha256(staged) != inputs[role]["sha256"]:
            raise ValueError(f"The staged {role} baseline differs from its accepted digest")
        with tarfile.open(staged, "r|gz") as bundle:
            for member in bundle:
                if member.name == "terminal-engine-sdk-baseline/SHA256SUMS" and member.isfile():
                    with bundle.extractfile(member) as stream:
                        files_digest = hashlib.file_digest(stream, "sha256").hexdigest()
                    break
            else:
                raise ValueError(f"The staged {role} baseline has no file inventory")
        if evidence.get("files_sha256") != files_digest:
            raise ValueError(f"Private upgrade evidence does not identify the staged {role} clients")
    from native_package import sdk_archive_name
    sdk_name = sdk_archive_name(version)
    sdk_prefix = sdk_name.removesuffix(".tar.gz")
    public_sdk_files = set()
    public_sdk_links = {}
    with tarfile.open(native / sdk_name, "r|gz") as bundle:
        for member in bundle:
            if member.issym():
                name = PurePosixPath(member.name).relative_to(sdk_prefix).as_posix()
                public_sdk_links[f"sdk/{name}"] = member.linkname
            if member.isfile():
                name = PurePosixPath(member.name).relative_to(sdk_prefix).as_posix()
                with bundle.extractfile(member) as stream:
                    digest = hashlib.file_digest(stream, "sha256").hexdigest()
                if hashes.get(f"sdk/{name}") != digest:
                    raise ValueError(f"Private baseline SDK differs from its public SDK: {name}")
                public_sdk_files.add(f"sdk/{name}")
    if public_sdk_files != {name for name in hashes if name.startswith("sdk/")}:
        raise ValueError("Private baseline SDK has a different file set")
    if public_sdk_links != {name: target for name, target in links.items() if name.startswith("sdk/")}:
        raise ValueError("Private baseline SDK has different symbolic links")
    for language in DISTRIBUTIONS:
        name = package_name(language, version)
        if hashes.get(f"packages/{language}/{name}") != manifest["files"].get(name):
            raise ValueError(f"Private baseline contains a different tested {language} package")
    wheels = [name for name in manifest["files"] if name.endswith(".whl")]
    if len(wheels) != 1 or hashes.get(f"wheels/python/{wheels[0]}") != manifest["files"][wheels[0]]:
        raise ValueError("Private baseline contains a different tested Python wheel")
    for language in LANGUAGES:
        for name in ("replay.sh", "schema.json"):
            if f"clients/{language}/{name}" not in hashes:
                raise ValueError(f"Private baseline lacks the {language} replay client")
    return {"sha256": archive_digest, "version": version, "commit": commit,
            "glibc": baseline["glibc"], "languages": LANGUAGES}


def accept_release(directory, receipt, index=None, *, archives=None):
    """Retain exact tested private bytes and advance stable baselines after verified publication.

    The publication coordinator calls this only after every public destination verifies the same candidate.
    The index commit is last, so a crash can leave an unused object but never an incomplete accepted baseline.
    """
    from local_release import validate_receipt

    directory = Path(directory).absolute()
    if validate_receipt(directory, receipt["commit"], accepted=True, archives=archives) != receipt:
        raise ValueError("The published release differs from its local receipt")
    candidate = validate_output(directory, receipt["commit"], receipt["version"])
    checksum = receipt["artifacts"]["private"]["baseline.tar.gz"]
    if candidate["sha256"] != checksum:
        raise ValueError("The private baseline differs from the published candidate receipt")
    index_path = Path(index or os.environ.get("TE_STABLE_BASELINE_INDEX", DEFAULT_INDEX)).expanduser().absolute()
    private_directory(index_path.parent)
    with (index_path.parent / ".baseline-lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        current_index, selected = _selection(index_path)
        current = fingerprint(current_index)
        identity = {key: candidate[key] for key in ("version", "commit", "sha256")}
        built = receipt["native_inputs"]
        accepted = current["first"] == built["first"] and current["latest"] == identity
        if current != built and not accepted:
            raise ValueError("Accepted baselines changed; refusing to advance a different release")
        destination = private_directory(current_index.parent / "baselines" / checksum)
        archive = destination / "baseline.tar.gz"
        if archive.exists():
            if archive.is_symlink() or sha256(archive) != checksum:
                raise ValueError("Retained private baseline bytes changed")
        else:
            with tempfile.NamedTemporaryFile(dir=destination, delete=False) as stream:
                temporary = Path(stream.name)
                try:
                    with (directory / "private/baseline.tar.gz").open("rb") as source:
                        shutil.copyfileobj(source, stream, 1024 * 1024)
                    stream.flush()
                    os.fsync(stream.fileno())
                    if sha256(temporary) != checksum:
                        raise ValueError("Private baseline changed during durable retention")
                    os.replace(temporary, archive)
                    sync_directory(destination)
                finally:
                    temporary.unlink(missing_ok=True)
        sidecar = archive.with_name(archive.name + ".sha256")
        save_bytes(sidecar, f"{checksum}  {archive.name}\n".encode())
        save(destination / "acceptance.json", {
            "schema": 1, "repository": REPOSITORY, "target": TARGET, **identity,
            "native_manifest_sha256": receipt["artifacts"]["native"]["release-manifest.json"],
            "baseline_inputs": built,
        })
        stable = parse_version(receipt["version"])[3] is None
        if stable and not accepted:
            if parse_version(identity["version"])[:3] <= parse_version(selected["latest"]["version"])[:3]:
                raise ValueError("Refusing to replace a stable baseline with an older or same-version release")
            record = json.loads(current_index.read_text())
            record["targets"][TARGET]["latest"] = {
                **identity, "archive": archive.relative_to(current_index.parent).as_posix(),
                "sidecar": sidecar.relative_to(current_index.parent).as_posix(),
            }
            save(current_index, record)
        return {"retained": True, "stable": stable, "index": str(current_index),
                "archive": str(archive), **identity}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("private", type=Path)
    parser.add_argument("--index", type=Path)
    args = parser.parse_args()
    prepare(args.private, args.index)


if __name__ == "__main__":
    main()
