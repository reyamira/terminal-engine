#!/usr/bin/env python3
"""Resumable release preparation, checks, explicit publication and registry verification.

Requires Python 3.11+, Unix flock, and the tools used by the existing release gates.
No command commits or pushes. Only `publish` can upload crates.
"""
import argparse
import contextlib
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import urllib.error
import urllib.request

sys.dont_write_bytecode = True  # Release helpers must not dirty the checkout.
from release_versions import parse_version, prepare, workspace
from browser_package import validate as validate_browser
from build_lock import build_lock

ROOT = Path(__file__).resolve().parent.parent
STATE = ROOT / "target/release-driver"
STAGES = ("fmt", "licenses", "api", "features", "registry")
DIGEST_CACHE = {}


class ReleaseError(Exception):
    pass


def run(*args, capture=False, env=None, build=False):
    print("+ " + shlex.join(map(str, args)), flush=True)
    lock = build_lock(ROOT, os.environ if env is None else env) if build else contextlib.nullcontext(None)
    with lock as descriptor:
        if descriptor is not None:
            env = dict(os.environ if env is None else env, TE_BUILD_LOCK_FD=str(descriptor))
        result = subprocess.run(list(map(str, args)), cwd=ROOT, env=env, check=True,
                                stdout=subprocess.PIPE if capture else None,
                                pass_fds=() if descriptor is None else (descriptor,))
    return result.stdout if capture else None


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT)


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as stream:
        temporary = Path(stream.name)
        json.dump(value, stream, indent=2, sort_keys=True)
        stream.write("\n")
        stream.flush()
        os.fsync(stream.fileno())
    os.replace(temporary, path)
    # Persist the rename and any new directory links before an upload can start.
    directory = path.parent
    while directory.is_relative_to(STATE):
        descriptor = os.open(directory, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)
        directory = directory.parent


def load(path):
    try:
        return json.loads(path.read_text())
    except (ValueError, OSError) as error:
        raise ReleaseError(f"Cannot read receipt {path}: {error}") from error


@contextlib.contextmanager
def locked():
    if subprocess.run(["git", "check-ignore", "-q", "target/release-driver/state.json"],
                      cwd=ROOT).returncode != 0:
        raise ReleaseError("target/release-driver must be Git-ignored")
    STATE.mkdir(parents=True, exist_ok=True)
    with (STATE / "lock").open("a") as stream:
        try:
            fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise ReleaseError("Another release driver owns this checkout") from error
        yield


def packages(version=None, *, browser=True):
    manifests = workspace()
    versions = {data["package"]["version"] for data in manifests.values()}
    if len(versions) != 1 or (version is not None and versions != {version}):
        raise ReleaseError(f"Workspace versions do not match {version or 'each other'}: {versions}")
    current = next(iter(versions))
    parse_version(current)
    members = {path.parent.resolve() for path in manifests}
    for path, data in manifests.items():
        tables = [data, *data.get("target", {}).values()]
        for table in tables:
            for section in ("dependencies", "dev-dependencies", "build-dependencies"):
                for name, dep in table.get(section, {}).items():
                    if isinstance(dep, dict) and "path" in dep:
                        if ((path.parent / dep["path"]).resolve() not in members
                                or dep.get("version") != "=" + current):
                            raise ReleaseError(f"{path}: {name} must pin a workspace sibling to ={current}")
    if browser:
        validate_browser(current)
    return current, manifests


def digest_file(path):
    info = path.stat()
    identity = (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns)
    cached = DIGEST_CACHE.get(path)
    if cached is not None and cached[0] == identity:
        return cached[1]
    with path.open("rb") as stream:
        checksum = hashlib.file_digest(stream, "sha256").hexdigest()
        after = os.fstat(stream.fileno())
    if identity != (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns, after.st_ctime_ns):
        raise ReleaseError(f"Input changed while hashing: {path}")
    DIGEST_CACHE[path] = (identity, checksum)
    return checksum


def hash_path(digest, path, active=None):
    active = set() if active is None else active
    info = path.lstat()
    digest.update(str(path).encode() + b"\0" + str(stat.S_IMODE(info.st_mode)).encode() + b"\0")
    if path.is_symlink():
        destination = path.resolve(strict=True)
        digest.update(b"link\0" + os.fsencode(os.readlink(path)) + b"\0")
        if destination in active:
            raise ReleaseError(f"Cyclic input symlink: {path}")
        hash_path(digest, destination, active | {destination})
    elif path.is_dir():
        digest.update(b"directory\0")
        for child in sorted(path.iterdir()):
            hash_path(digest, child, active)
    elif path.is_file():
        digest.update(b"file\0" + digest_file(path).encode() + b"\0")
    else:
        raise ReleaseError(f"Unsupported release input: {path}")


def tool_identity():
    commands = (("cargo", "--version"), ("rustc", "-Vv"), ("rustc", "+nightly", "-Vv"),
                ("cargo", "fmt", "--version"), ("cargo", "hack", "--version"),
                ("cargo", "semver-checks", "--version"), ("cargo", "public-api", "--version"),
                ("cargo", "+nightly", "public-api", "--version"),
                ("bash", "--version"), (os.environ.get("ZIG", "zig"), "version"))
    return [(command, run(*command, capture=True).decode()) for command in commands]


def fingerprint(baseline, tools):
    if "DOCS_RS" in os.environ:
        raise ReleaseError("Unset DOCS_RS; documentation builds do not verify native release inputs")
    digest = hashlib.sha256()
    head = git("rev-parse", "HEAD").decode().strip()
    environment = {key: value for key, value in os.environ.items()
                   if (key.startswith(("CARGO_", "RUST", "GHOSTTY_", "ZIG", "PKG_CONFIG", "CC_", "CXX_"))
                       or key in ("PATH", "CC", "CXX", "CFLAGS", "CXXFLAGS", "CPPFLAGS", "LDFLAGS",
                                  "LD_LIBRARY_PATH", "SDKROOT", "MACOSX_DEPLOYMENT_TARGET"))
                   and not any(secret in key for secret in ("TOKEN", "PASSWORD", "SECRET"))}
    digest.update(json.dumps([1, baseline, head, tools, environment, sys.version], sort_keys=True).encode())
    files = set(git("ls-files", "--cached", "--others", "--exclude-standard", "-z").split(b"\0")) - {b""}
    for name in sorted(files):
        path = ROOT / os.fsdecode(name)
        if path.exists() or path.is_symlink():
            hash_path(digest, path)
        else:
            digest.update(b"missing\0" + name + b"\0")
    if os.environ.get("GHOSTTY_SOURCE_DIR"):
        raise ReleaseError("Unset GHOSTTY_SOURCE_DIR; release checks require the pinned archive")
    for key in ("GHOSTTY_SOURCE_ARCHIVE", "GHOSTTY_ZIG_SYSTEM_DIR"):
        value = os.environ.get(key)
        if not value:
            raise ReleaseError(f"Set {key} before check or publish")
        path = Path(value).resolve(strict=True)
        if (key.endswith("ARCHIVE") and not path.is_file()) or (key.endswith("DIR") and not path.is_dir()):
            raise ReleaseError(f"Invalid {key}: {path}")
        hash_path(digest, path)
    zig = shutil.which(os.environ.get("ZIG", "zig"))
    if not zig:
        raise ReleaseError("Cannot find Zig")
    hash_path(digest, Path(zig))
    cargo_home = Path(os.environ.get("CARGO_HOME", str(Path.home() / ".cargo")))
    for path in (cargo_home / "config", cargo_home / "config.toml"):
        if path.exists():
            hash_path(digest, path)
    return digest.hexdigest(), head


def archive_info(path, name, version, commit):
    with tarfile.open(path, "r:gz") as archive:
        prefix = f"{name}-{version}/"
        def member(relative):
            matches = [entry for entry in archive.getmembers() if entry.name == prefix + relative]
            if len(matches) != 1 or not matches[0].isfile() or matches[0].size > 1024 * 1024:
                raise ReleaseError(f"Invalid {relative} in {path}")
            return archive.extractfile(matches[0]).read()
        vcs = json.loads(member(".cargo_vcs_info.json"))["git"]
        package = tomllib.loads(member("Cargo.toml").decode())["package"]
        if vcs.get("sha1") != commit or vcs.get("dirty", False):
            raise ReleaseError(f"{path}: archive does not identify clean revision {commit}")
        if (package["name"], package["version"]) != (name, version):
            raise ReleaseError(f"{path}: archive package identity mismatch")


def checked_archives(output, version, manifests, commit, clean):
    expected = {data["package"]["name"] for data in manifests.values()
                if data["package"].get("publish") is not False and data["package"].get("publish") != []}
    records = {}
    for line in (output / "SHA256SUMS").read_text().splitlines():
        checksum, relative = line.split("  ", 1)
        path = (output / relative).resolve(strict=True)
        if not path.is_relative_to(output.resolve()) or not re.fullmatch(r"[a-f0-9]{64}", checksum):
            raise ReleaseError("Invalid prepared archive path or checksum")
        suffix = f"-{version}.crate"
        if not path.name.endswith(suffix):
            raise ReleaseError(f"Unexpected archive: {path}")
        name = path.name[:-len(suffix)]
        if name not in expected or name in records or digest_file(path) != checksum:
            raise ReleaseError(f"Unexpected or changed prepared archive: {path}")
        if clean:
            archive_info(path, name, version, commit)
        records[name] = {"path": str(path), "sha256": checksum}
    if records.keys() != expected:
        raise ReleaseError("Prepared archives do not cover every publishable package")
    return records


def check(baseline):
    version, manifests = packages()
    tools = tool_identity()
    identity, commit = fingerprint(baseline, tools)
    directory = STATE / "checks" / identity
    receipt_path = directory / "receipt.json"
    receipt = load(receipt_path) if receipt_path.exists() else {
        "schema": 1, "fingerprint": identity, "commit": commit, "version": version,
        "baseline": baseline, "completed": []}
    completed = receipt.get("completed")
    if (receipt.get("schema") != 1 or receipt.get("fingerprint") != identity
            or receipt.get("commit") != commit or receipt.get("version") != version
            or receipt.get("baseline") != baseline or not isinstance(completed, list)
            or completed != list(STAGES[:len(completed)])):
        raise ReleaseError("Invalid or incompatible check receipt; no cached stage can be reused")
    output = directory / "registry"
    commands = {
        "fmt": ("cargo", "fmt", "--all", "--", "--check"),
        "licenses": (sys.executable, "scripts/check-licenses.py"),
        "api": ("bash", "scripts/check-release.sh", baseline, "--api-only"),
        "features": ("bash", "scripts/check-release.sh", baseline, "--features-only"),
        "registry": ("bash", "scripts/prepare-registry.sh", "--dry-run", str(output)),
    }
    for stage in STAGES:
        if stage in receipt["completed"]:
            print(f"Reusing successful stage: {stage}")
        else:
            run(*commands[stage], build=stage in ("api", "features", "registry"))
            if fingerprint(baseline, tools)[0] != identity:
                raise ReleaseError("Release inputs changed during check; no successful stage was recorded")
            if stage == "registry":
                receipt["archives"] = checked_archives(output, version, manifests, commit,
                                                       clean=not git("status", "--porcelain", "--untracked-files=all"))
            receipt["completed"].append(stage)
            save(receipt_path, receipt)
    archives = checked_archives(output, version, manifests, commit,
                                clean=not git("status", "--porcelain", "--untracked-files=all"))
    if archives != receipt.get("archives"):
        raise ReleaseError("Checked artifacts changed; remove this check receipt and run check again")
    if fingerprint(baseline, tools)[0] != identity:
        raise ReleaseError("Release inputs changed during check")
    save(STATE / "verified.json", receipt)
    print(f"Completed verification: {version}, {commit}, baseline {baseline}")


def clean_pushed_main():
    if git("status", "--porcelain", "--untracked-files=all"):
        raise ReleaseError("Publication requires a clean checkout, including untracked files")
    if git("symbolic-ref", "--short", "HEAD").decode().strip() != "main":
        raise ReleaseError("Publication requires branch main")
    commit = git("rev-parse", "HEAD").decode().strip()
    upstream = git("rev-parse", "--abbrev-ref", "main@{upstream}").decode().strip()
    if upstream != "origin/main":
        raise ReleaseError("main must track origin/main")
    repository = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]["repository"].rstrip("/")
    origin = git("remote", "get-url", "--push", "origin").decode().strip().removesuffix(".git")
    allowed = {repository, repository.replace("https://github.com/", "git@github.com:")}
    if origin not in allowed:
        raise ReleaseError("origin push URL does not match the package repository")
    # Query the server instead of trusting a stale remote-tracking branch. No fetch or push.
    rows = git("ls-remote", "--exit-code", origin, "refs/heads/main").decode().splitlines()
    if len(rows) != 1 or rows[0].split() != [commit, "refs/heads/main"]:
        raise ReleaseError("HEAD is not the current pushed origin/main revision")
    return commit


def download(url, destination=None, missing=False):
    request = urllib.request.Request(url, headers={"User-Agent": "terminal-engine-release-driver/1"})
    try:
        with urllib.request.urlopen(request, timeout=60) as response:
            if destination is None:
                return response.read()
            with destination.open("wb") as stream:
                shutil.copyfileobj(response, stream)
    except urllib.error.HTTPError as error:
        if missing and error.code == 404:
            return None
        raise ReleaseError(f"Registry request failed: {url}: HTTP {error.code}") from error


def published(name, version, commit, expected=None):
    if len(name) == 1:
        prefix = "1"
    elif len(name) == 2:
        prefix = "2"
    elif len(name) == 3:
        prefix = "3/" + name[0]
    else:
        prefix = name[:2] + "/" + name[2:4]
    index = download(f"https://index.crates.io/{prefix}/{name}", missing=True)
    if index is None:
        return None
    matches = [entry for entry in map(json.loads, index.splitlines()) if entry["vers"] == version]
    if not matches:
        return None
    if len(matches) != 1 or matches[0].get("yanked"):
        raise ReleaseError(f"{name} {version}: duplicate or yanked registry entry")
    checksum = matches[0]["cksum"]
    if expected is not None and checksum != expected:
        raise ReleaseError(f"{name} {version}: registry checksum differs from the checked archive")
    with tempfile.TemporaryDirectory(dir=STATE) as directory:
        path = Path(directory) / f"{name}-{version}.crate"
        download(f"https://static.crates.io/crates/{name}/{name}-{version}.crate", path)
        if digest_file(path) != checksum:
            raise ReleaseError(f"{name} {version}: downloaded archive does not match crates.io checksum")
        archive_info(path, name, version, commit)
    return checksum


def publish(version, baseline, resume):
    _, manifests = packages(version)
    commit = clean_pushed_main()
    tools = tool_identity()
    identity, _ = fingerprint(baseline, tools)
    receipt = load(STATE / "verified.json")
    if (receipt.get("fingerprint") != identity or receipt.get("commit") != commit
            or receipt.get("version") != version or receipt.get("baseline") != baseline
            or receipt.get("completed") != list(STAGES)):
        raise ReleaseError("No completed verification for these exact release inputs; run check BASELINE")
    output = STATE / "checks" / identity / "registry"
    archives = checked_archives(output, version, manifests, commit, clean=True)
    if archives != receipt.get("archives"):
        raise ReleaseError("Verified archives changed; publication is blocked")
    path = STATE / "publications" / f"{version}.json"
    publication = load(path) if path.exists() else {"fingerprint": identity, "commit": commit, "packages": {}}
    if publication.get("fingerprint") != identity or publication.get("commit") != commit:
        raise ReleaseError("This version has a publication attempt with different inputs; inspect its receipt")
    missing = []
    # Reconcile the exact staged archives before asking Cargo to order and upload
    # the remaining dependency graph. Never retry an ambiguous upload implicitly.
    for name in archives:
        if published(name, version, commit, archives[name]["sha256"]):
            publication["packages"][name] = "verified"
        elif name in publication["packages"] and (
            publication["packages"][name] == "verified" or not resume
        ):
            raise ReleaseError(f"{name}: previous attempt is not visible; confirm the registry state before --resume")
        else:
            missing.append(name)
    if missing:
        if fingerprint(baseline, tools)[0] != identity or clean_pushed_main() != commit:
            raise ReleaseError("Release inputs or pushed main changed before upload")
        publication["packages"].update(dict.fromkeys(missing, "upload-started"))
        save(path, publication)
        args = [flag for name in missing for flag in ("-p", name)]
        run("cargo", "publish", "--registry", "crates-io", "--locked", "--no-verify", *args,
            env=dict(os.environ, CARGO_NET_OFFLINE="false"))
        for name in missing:
            if not published(name, version, commit, archives[name]["sha256"]):
                raise ReleaseError(f"{name}: upload is not visible yet; rerun publish to reconcile")
            publication["packages"][name] = "verified"
            save(path, publication)
    print(f"Published and verified {version} at {commit}")


def verify(version):
    _, manifests = packages(version, browser=False)
    commit = git("rev-parse", "HEAD").decode().strip()
    receipt_path = STATE / "verified.json"
    receipt = load(receipt_path) if receipt_path.exists() else {}
    expected = receipt.get("archives", {}) if (receipt.get("version"), receipt.get("commit")) == (version, commit) else {}
    for data in manifests.values():
        if data["package"].get("publish") in (False, []):
            continue
        name = data["package"]["name"]
        checksum = published(name, version, commit, expected.get(name, {}).get("sha256"))
        if checksum is None:
            raise ReleaseError(f"Not published: {name} {version}")
        print(f"Verified {name} {version}: {checksum}, commit {commit}")


def version_argument(value):
    try:
        parse_version(value)
    except ValueError as error:
        raise argparse.ArgumentTypeError(str(error)) from error
    return value


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("prepare", help="update versions, exact pins, current references and consumer lockfiles").add_argument("version", type=version_argument)
    commands.add_parser("check", help="resume content-matched checks and one registry rehearsal").add_argument("baseline", type=version_argument)
    publication = commands.add_parser("publish", help="UPLOAD to crates.io from verified, clean, pushed main only")
    publication.add_argument("version", type=version_argument)
    publication.add_argument("baseline", type=version_argument)
    publication.add_argument("--resume", action="store_true", help="retry missing uploads after manually confirming their absence")
    commands.add_parser("verify", help="read crates.io archives and validate checksums and embedded HEAD").add_argument("version", type=version_argument)
    artifacts = commands.add_parser("artifacts", help="build local browser host, Iroh and npm archives; never upload")
    artifacts.add_argument("--output", type=Path, default=ROOT / "target/packages")
    args = parser.parse_args()
    try:
        with locked():
            if args.command == "prepare":
                prepare(args.version)
                packages(args.version)
            elif args.command == "check":
                check(args.baseline)
            elif args.command == "artifacts":
                version, _ = packages()
                # The WASM modules and native host otherwise each start a cold Zig cache.
                env = {"ZIG_GLOBAL_CACHE_DIR": str(ROOT / "target/zig-global-cache"), **os.environ}
                run(sys.executable, "scripts/package-browser.py", "artifacts",
                    "--release-version", version, "--output", args.output.resolve(), env=env, build=True)
            elif args.command == "publish":
                publish(args.version, args.baseline, args.resume)
            else:
                verify(args.version)
    except (ReleaseError, OSError, ValueError, KeyError, tarfile.TarError, subprocess.CalledProcessError) as error:
        print(f"Release failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
