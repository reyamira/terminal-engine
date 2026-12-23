#!/usr/bin/env python3
"""Resumable release preparation, checks, explicit publication and registry verification.

Requires Python 3.11+, Unix flock, and the tools used by the existing release gates.
No command commits or pushes. Publication and signing handoff require explicit commands.
"""
import argparse
import concurrent.futures
import contextlib
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import select
import shlex
import shutil
import signal
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib
import urllib.error
import urllib.request
import urllib.parse
import zipfile

sys.dont_write_bytecode = True  # Release helpers must not dirty the checkout.
from release_versions import parse_version, prepare, workspace
from browser_package import validate as validate_browser
from build_lock import build_lock
import hosted_release
from hosted_release import REPOSITORY
from products import BASELINE_ARTIFACT

ROOT = Path(__file__).resolve().parent.parent
STATE = ROOT / "target/release-driver"
STAGES = ("fmt", "licenses", "api", "features", "registry")
# A hosted release also runs these Linux x86_64 jobs. Local releases run the same commands
# with the hosted compiler and profile: stage -> command, environment.
LINUX_RUST = "1.96.0"
LINUX_STAGES = {
    "contracts": (("bash", "scripts/check-behavior.sh", "all"),
                  {"CARGO_TARGET_DIR": "target/behavior/cargo"}),
    "source": (("bash", "scripts/check-source-consumer.sh"),
               {"CARGO_TARGET_DIR": "target/external-consumer"}),
    "vulkan": (("bash", "scripts/check-gpu-portability.sh", "build"),
               {"CARGO_TARGET_DIR": "target/gpu-portability", "CARGO_INCREMENTAL": "0",
                "CARGO_PROFILE_RELEASE_OPT_LEVEL": "0", "LIBGHOSTTY_VT_SYS_OPTIMIZE": "ReleaseFast"}),
}
LOCAL_STAGES = (*STAGES, *LINUX_STAGES)
STOP_GRACE = 10  # Seconds between SIGTERM and SIGKILL.
# These stages use separate Cargo targets, so the lanes can overlap. Each lane runs in order.
LINUX_LANES = (("contracts",), ("source", "vulkan"))
DIGEST_CACHE = {}
NATIVE_FEATURES = ["local", "remote", "device", "directory"]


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


def start_group(args, env):
    """Start a command in its own process group. The pipe closes when its last process exits.

    Use wait_group for the result, then stop_groups to end and reap the group.
    """
    print("+ " + shlex.join(map(str, args)), flush=True)
    alive, inherited = os.pipe()
    try:
        return subprocess.Popen(list(map(str, args)), cwd=ROOT, env=env, start_new_session=True,
                                pass_fds=(inherited,)), alive
    except BaseException:
        os.close(alive)
        raise
    finally:
        os.close(inherited)


def wait_group(process):
    """Return the launcher's exit code without reaping it, so the group ID stays reserved."""
    try:
        result = os.waitid(os.P_PID, process.pid, os.WEXITED | os.WNOWAIT)
    except ChildProcessError:  # stop_groups reaped it first.
        return process.wait()
    return result.si_status if result.si_code == os.CLD_EXITED else -result.si_status


def stop_groups(groups):
    """End and reap every group. Return the processes whose groups still ran.

    A launcher can exit before its children do, so its own exit proves nothing about the group.
    """
    def ended(alive, timeout):
        return bool(select.select([alive], [], [], timeout)[0])

    active = [process for process, alive in groups if not ended(alive, 0)]
    for process, _alive in groups:
        with contextlib.suppress(ProcessLookupError):
            os.killpg(process.pid, signal.SIGTERM)
    deadline = time.monotonic() + STOP_GRACE
    for process, alive in groups:
        stopped = ended(alive, max(0, deadline - time.monotonic()))
        # A child can close the pipe and ignore SIGTERM. Always finish with SIGKILL.
        with contextlib.suppress(ProcessLookupError):
            os.killpg(process.pid, signal.SIGKILL)
        process.wait()
        if not stopped and not ended(alive, 1):
            print(f"Warning: a process that left group {process.pid} still runs", file=sys.stderr)
    return active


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


def native_python_prerequisites():
    """Load the wheel validation API before expensive release work."""
    try:
        from packaging.utils import parse_wheel_filename
        from packaging.version import Version
    except ImportError as error:
        command = shlex.join([sys.executable, "-m", "pip", "install", "--upgrade", "packaging"])
        raise ReleaseError(
            f"Native release validation requires packaging for {sys.executable}. "
            f"Install it in the release Python environment: {command}. "
            "If this Python is system-managed, use a virtual environment."
        ) from error
    return parse_wheel_filename, Version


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


def private_artifacts(paths):
    """Reject non-public bytes without loading or executing candidate payloads."""
    from artifact_privacy import require_private
    prefixes = [str(ROOT), str(Path.home())]
    if os.environ.get("RUNNER_TEMP"):
        prefixes.append(os.environ["RUNNER_TEMP"])
    return require_private(paths, forbidden_prefixes=prefixes)


def linux_environment(stage, env):
    """Use the hosted settings and pinned sources, not the caller's target or a prebuilt VT."""
    result = {key: value for key, value in env.items() if key not in ("TE_CI_VT", "TE_CI_VT_MANIFEST_SHA256")}
    return result | {"RUSTUP_TOOLCHAIN": LINUX_RUST} | LINUX_STAGES[stage][1]


def run_linux(pending, env, jobs, record):
    """Overlap independent checks within one job budget. Record each success; stop the rest on failure."""
    lanes = [lane for lane in ([stage for stage in lane if stage in pending] for lane in LINUX_LANES) if lane]
    if jobs is None or int(jobs) < len(lanes):
        lanes = [list(pending)]
    else:
        env = dict(env, CARGO_BUILD_JOBS=str(int(jobs) // len(lanes)))
    groups, futures = [], {}
    pool = concurrent.futures.ThreadPoolExecutor(max_workers=len(lanes))

    def start(lane):
        process, alive = start_group(LINUX_STAGES[lane[0]][0], linux_environment(lane[0], env))
        groups.append((process, alive))
        futures[pool.submit(wait_group, process)] = lane

    try:
        for lane in lanes:
            start(lane)
        while futures:
            done = concurrent.futures.wait(futures, return_when=concurrent.futures.FIRST_COMPLETED).done
            # Keep a success that finished together with a failure.
            for future in sorted(done, key=lambda item: item.result() != 0):
                stage, *rest = futures.pop(future)
                if future.result():
                    raise subprocess.CalledProcessError(future.result(), LINUX_STAGES[stage][0])
                record(stage)
                if rest:
                    start(rest)
    finally:
        try:
            stop_groups(groups)
        finally:
            pool.shutdown(wait=True)
            for _process, alive in groups:
                os.close(alive)


def check(baseline, *, expected=None, jobs=None, linux=False):
    """Run or resume checks. A jobs limit reaches the stages, not the input identity.

    Publication needs only STAGES. A local release sets linux to add LINUX_STAGES.
    """
    version, manifests = packages()
    tools = tool_identity()
    identity, commit = fingerprint(baseline, tools)
    if expected is not None and identity != expected:
        raise ReleaseError("Local release verification inputs changed; use a new output directory")
    directory = STATE / "checks" / identity
    receipt_path = directory / "receipt.json"
    receipt = load(receipt_path) if receipt_path.exists() else {
        "schema": 1, "fingerprint": identity, "commit": commit, "version": version,
        "baseline": baseline, "completed": []}
    completed = receipt.get("completed")
    if (receipt.get("schema") != 1 or receipt.get("fingerprint") != identity
            or receipt.get("commit") != commit or receipt.get("version") != version
            or receipt.get("baseline") != baseline or not isinstance(completed, list)
            or completed != [stage for stage in LOCAL_STAGES if stage in completed]
            or completed[:len(STAGES)] != list(STAGES[:len(completed)])):
        raise ReleaseError("Invalid or incompatible check receipt; no cached stage can be reused")
    output = directory / "registry"
    commands = {
        "fmt": ("cargo", "fmt", "--all", "--", "--check"),
        "licenses": (sys.executable, "scripts/check-licenses.py"),
        "api": ("bash", "scripts/check-release.sh", baseline, "--api-only"),
        "features": ("bash", "scripts/check-release.sh", baseline, "--features-only"),
        "registry": ("bash", "scripts/prepare-registry.sh", "--dry-run", str(output)),
    }

    def record(stage):
        if fingerprint(baseline, tools)[0] != identity:
            raise ReleaseError("Release inputs changed during check; no successful stage was recorded")
        if stage == "registry":
            receipt["archives"] = checked_archives(output, version, manifests, commit,
                                                   clean=not git("status", "--porcelain", "--untracked-files=all"))
        receipt["completed"] = [name for name in LOCAL_STAGES if name in (*receipt["completed"], stage)]
        save(receipt_path, receipt)

    env = dict(os.environ) if jobs is None else dict(os.environ, CARGO_BUILD_JOBS=str(jobs))
    required = LOCAL_STAGES if linux else STAGES
    for stage in required:
        if stage in receipt["completed"]:
            print(f"Reusing successful stage: {stage}")
    pending = [stage for stage in required if stage not in receipt["completed"]]
    for stage in pending:
        if stage in STAGES:
            run(*commands[stage], env=env, build=stage in ("api", "features", "registry"))
            record(stage)
    if pending := [stage for stage in pending if stage in LINUX_STAGES]:
        if subprocess.run(["rustup", "run", LINUX_RUST, "cargo", "--version"],
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode:
            run("rustup", "toolchain", "install", LINUX_RUST, "--profile", "minimal", "--no-self-update")
        run_linux(pending, env, jobs, record)
    archives = checked_archives(output, version, manifests, commit,
                                clean=not git("status", "--porcelain", "--untracked-files=all"))
    if archives != receipt.get("archives"):
        raise ReleaseError("Checked artifacts changed; remove this check receipt and run check again")
    private_artifacts([Path(record["path"]) for record in archives.values()])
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
            or (receipt.get("completed") or [])[:len(STAGES)] != list(STAGES)):
        raise ReleaseError("No completed verification for these exact release inputs; run check BASELINE")
    output = STATE / "checks" / identity / "registry"
    archives = checked_archives(output, version, manifests, commit, clean=True)
    if archives != receipt.get("archives"):
        raise ReleaseError("Verified archives changed; publication is blocked")
    private_artifacts([Path(record["path"]) for record in archives.values()])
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
    save(path, publication)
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


def github_json(endpoint, *options):
    return json.loads(run("gh", "api", endpoint, *options, capture=True))


def download_private_baseline(url, destination):
    class HTTPSOnly(urllib.request.HTTPRedirectHandler):
        def redirect_request(self, request, response, code, message, headers, newurl):
            if urllib.parse.urlsplit(newurl).scheme != "https":
                raise ReleaseError("Private baseline redirects must use HTTPS")
            return super().redirect_request(request, response, code, message, headers, newurl)
    try:
        request = urllib.request.Request(url, headers={"User-Agent": "terminal-engine-release-driver/1"})
        with urllib.request.build_opener(HTTPSOnly()).open(request, timeout=30) as source, destination.open("wb") as target:
            shutil.copyfileobj(source, target)
    except (OSError, ValueError):
        raise ReleaseError("Cannot download private baseline; check its configured secret URL") from None


def native_baselines(output):
    """Fetch private, digest-pinned clients. No publication or workflow dispatch occurs."""
    from native_package import sdk_archive_name, sdk_is_stable
    version, _ = packages()
    bootstrap = os.environ.get("TE_SDK_BASELINE_BOOTSTRAP") == "1"
    selected = {}
    for label in ("FIRST", "LATEST"):
        artifact = os.environ.get(f"NATIVE_BASELINE_{label}_ID", "")
        url = os.environ.get(f"NATIVE_BASELINE_{label}_URL", "")
        checksum = os.environ.get(f"NATIVE_BASELINE_{label}_SHA256", "")
        if artifact or url or checksum:
            if bool(artifact) == bool(url) or not re.fullmatch(r"[0-9a-f]{64}", checksum):
                raise ReleaseError(f"{label}: supply one private artifact ID or secret HTTPS URL and trusted baseline SHA256")
            if artifact and not re.fullmatch(r"[1-9][0-9]*", artifact):
                raise ReleaseError(f"{label}: invalid private artifact ID")
            parsed = urllib.parse.urlsplit(url)
            if url and (parsed.scheme != "https" or not parsed.netloc or parsed.username or parsed.password or parsed.fragment):
                raise ReleaseError(f"{label}: private baseline URL must use HTTPS without credentials or a fragment")
            selected[label] = (artifact, url, checksum)
    if bootstrap:
        if not sdk_is_stable(version) or selected:
            raise ReleaseError("Bootstrap requires the first stable SDK and no previous baseline inputs")
        pages = github_json(f"repos/{REPOSITORY}/releases?per_page=100", "--paginate", "--slurp")
        for release in (release for page in pages for release in page):
            try:
                previous = release["tag_name"].removeprefix("v")
                stable = sdk_is_stable(previous)
            except ValueError:
                continue
            if stable and any(asset["name"] == sdk_archive_name(previous) for asset in release["assets"]):
                raise ReleaseError("A stable native SDK already exists; first and latest baselines are mandatory")
    elif sdk_is_stable(version) and set(selected) != {"FIRST", "LATEST"}:
        raise ReleaseError("Stable SDK checks require first and latest trusted baselines, or explicit initial bootstrap")
    if output.exists():
        raise ReleaseError(f"Refusing to replace baseline inputs: {output}")
    output.mkdir(parents=True)
    environment = {"TE_SDK_REQUIRE_BASELINES": "1", "TE_SDK_BASELINE_BOOTSTRAP": "1" if bootstrap else "0"}
    for label, (artifact, url, checksum) in selected.items():
        destination = output / label.lower()
        destination.mkdir()
        archive = destination / "baseline.tar.gz"
        if url:
            download_private_baseline(url, archive)
        else:
            metadata = github_json(f"repos/{REPOSITORY}/actions/artifacts/{artifact}")
            if metadata["expired"] or not metadata["name"].startswith(BASELINE_ARTIFACT):
                raise ReleaseError(f"{label}: artifact is expired or is not a private Linux client baseline")
            with tempfile.TemporaryFile() as stream:
                subprocess.run(["gh", "api", f"repos/{REPOSITORY}/actions/artifacts/{artifact}/zip"],
                               cwd=ROOT, stdout=stream, check=True)
                stream.seek(0)
                with zipfile.ZipFile(stream) as bundle, bundle.open("baseline.tar.gz") as source, archive.open("wb") as target:
                    shutil.copyfileobj(source, target)
        if digest_file(archive) != checksum:
            raise ReleaseError(f"{label}: baseline differs from its trusted SHA256")
        archive.with_name(archive.name + ".sha256").write_text(f"{checksum}  {archive.name}\n")
        environment[f"TE_SDK_BASELINE_{label}"] = str(archive)
    with Path(os.environ["GITHUB_ENV"]).open("a") as stream:
        for name, value in environment.items():
            stream.write(f"{name}={value}\n")
    print("Prepared digest-pinned private baseline inputs; no client archive is a public release asset")


def native_payload(directory, version, commit):
    """Check all seven exact tested packages without loading or rebuilding native code."""
    parse_wheel_filename, Version = native_python_prerequisites()
    from native_package import GLIBC_LIMIT, sdk_archive_name, sdk_is_stable
    from native_distributions import LANGUAGES as DISTRIBUTIONS, find_package, validate_package
    archive = directory / sdk_archive_name(version)
    wheels = list(directory.glob("terminal_engine_bindings-*-py3-none-linux_x86_64.whl"))
    if len(wheels) != 1:
        raise ReleaseError("Expected exactly one tested Linux Python wheel")
    wheel = wheels[0]
    distributions = {language: find_package(directory, language, version) for language in DISTRIBUTIONS}
    expected = {"runtime.json", *(name for path in (archive, wheel, *distributions.values())
                                for name in (path.name, path.name + ".sha256"))}
    actual = {path.name for path in directory.iterdir()} - {"release-manifest.json"}
    if actual != expected or any(not path.is_file() or path.is_symlink() for path in directory.iterdir()):
        raise ReleaseError("Native release payload contains missing or unexpected files")
    for path in (archive, wheel, *distributions.values()):
        if (directory / (path.name + ".sha256")).read_text() != f"{digest_file(path)}  {path.name}\n":
            raise ReleaseError(f"Native release checksum mismatch: {path.name}")
    with tarfile.open(archive, "r:gz") as bundle:
        prefix = archive.name.removesuffix(".tar.gz")
        record = json.load(bundle.extractfile(f"{prefix}/BUILD.json"))
        with bundle.extractfile(f"{prefix}/lib/libterminal_engine_interop.so.1") as library:
            library_digest = hashlib.file_digest(library, "sha256").hexdigest()
    if (record["schema"] != 1 or record["name"] != "terminal-engine-c"
            or record["version"] != version or record["features"] != NATIVE_FEATURES
            or record["target"]["os"] != "linux" or record["target"]["architecture"] != "x86_64"
            or not record["target"]["minimum_glibc"]
            or tuple(map(int, record["target"]["minimum_glibc"].split("."))) > tuple(map(int, GLIBC_LIMIT.split(".")))
            or record["target"]["library_sha256"] != library_digest
            or not re.fullmatch(r"[0-9a-f]{40}", commit)
            or record["source"]["commit"] != commit or record["source"]["dirty"] is not False
            or record["source"]["profile"] != "release"
            or record["source"]["settings"].get("TE_SDK_COMPAT_BUILD", "0") != "0"):
        raise ReleaseError("C SDK does not match the full-feature release source and target")
    with zipfile.ZipFile(wheel) as bundle:
        info = json.loads(bundle.read("terminal_engine_bindings/_build.json"))
        with bundle.open("terminal_engine_bindings/libterminal_engine_bindings.so") as library:
            wheel_library_digest = hashlib.file_digest(library, "sha256").hexdigest()
    if (info["engine_version"] != version or info["features"] != NATIVE_FEATURES
            or info["variant"] != "directory" or info["source"] != record["source"]
            or info["target"] != record["target"] or wheel_library_digest != library_digest):
        raise ReleaseError("Tested wheel and tested C SDK do not contain the same full-feature library")
    name, wheel_version, _build, tags = parse_wheel_filename(wheel.name)
    if (name != "terminal-engine-bindings" or wheel_version != Version(version + "+directory")
            or {str(tag) for tag in tags} != {"py3-none-linux_x86_64"}
            or info["version"] != str(wheel_version)):
        raise ReleaseError("Tested Python wheel has a different package identity or target")
    for language, path in distributions.items():
        validate_package(path, language, record)
    runtime = load(directory / "runtime.json")
    if (runtime["system"] != "Linux" or runtime["machine"] != "x86_64"
            or runtime["glibc_symbol_floor"] != record["target"]["minimum_glibc"]):
        raise ReleaseError("Runtime report does not match the packaged Linux library")
    return {
        "schema": 1, "repository": REPOSITORY, "commit": commit, "version": version,
        "distribution_status": "stable" if sdk_is_stable(version) else "preview",
        "features": NATIVE_FEATURES, "target": record["target"],
        "files": {name: digest_file(directory / name) for name in sorted(expected)},
    }


def seal_native(directory):
    version, _ = packages()
    commit = git("rev-parse", "HEAD").decode().strip()
    if git("status", "--porcelain", "--untracked-files=all"):
        raise ReleaseError("Native release export requires a clean source checkout")
    record = native_payload(directory, version, commit)
    private_artifacts([directory])
    record["compatibility"] = {
        "initial_stable_bootstrap": os.environ.get("TE_SDK_BASELINE_BOOTSTRAP") == "1",
        "baseline_sha256": {
            label.lower(): digest_file(Path(os.environ[f"TE_SDK_BASELINE_{label}"]))
            for label in ("FIRST", "LATEST") if os.environ.get(f"TE_SDK_BASELINE_{label}")
        },
    }
    save(directory / "release-manifest.json", record)
    print(f"Sealed all seven exact tested native SDK packages: {directory}")


def hosted_run(run_id, *, completed=True):
    """Read one release dispatch of this exact commit with the jobs and artifacts of all its attempts."""
    commit = git("rev-parse", "HEAD").decode().strip()
    endpoint = f"repos/{REPOSITORY}/actions/runs/{run_id}"
    record = github_json(endpoint)
    hosted_release.require_source(record, commit, ("release",))
    if completed:
        hosted_release.require_success(record)
    pages = ("--paginate", "--slurp")
    return (record, hosted_release.listed(github_json(f"{endpoint}/jobs?filter=all&per_page=100", *pages), "jobs"),
            hosted_release.listed(github_json(f"{endpoint}/artifacts?per_page=100", *pages), "artifacts"))


def release_evidence(run_id, package):
    """Let the current run sign only its exact tested package, after every release job succeeded.

    A partial rerun keeps successful jobs, so this reads job results instead of the outputs of each attempt.
    """
    record, jobs, artifacts = hosted_run(run_id, completed=False)
    for choices in (*hosted_release.RELEASE_JOBS,
                    *hosted_release.optional_platform_jobs({job["name"] for job in jobs})):
        hosted_release.successful_job(jobs, choices, record)
    artifact = hosted_release.job_artifact(record, jobs, artifacts, hosted_release.PACKAGE)
    if artifact["id"] != package:
        raise ReleaseError("The SDK job reported a different artifact than its successful execution uploaded")
    with Path(os.environ["GITHUB_OUTPUT"]).open("a") as stream:
        stream.write(f"package_id={package}\n")
    print(f"Selected {artifact['name']} ({package}), {artifact['digest']}")


@contextlib.contextmanager
def new_output(output):
    """Yield a private directory beside an output that does not exist yet."""
    if output.exists():
        raise ReleaseError(f"Refusing to replace release output: {output}")
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".hosted-release-", dir=output.parent) as temporary:
        yield Path(temporary)


def native_artifacts(run_id, output):
    """Download a successful exact-source release run, verify attestations, never upload."""
    version, _ = packages()
    record, jobs, artifacts = hosted_run(run_id)
    commit = record["head_sha"]
    # Signing can run in a later attempt than the build, so each artifact has its own attempt number.
    selected = [(producer, hosted_release.job_artifact(record, jobs, artifacts, producer))
                for producer in (hosted_release.PACKAGE, hosted_release.ATTESTATION)]
    with new_output(output) as temporary:
        stage, attestations = temporary / "payload", temporary / "attestations"
        for (producer, artifact), destination in zip(selected, (stage, attestations)):
            hosted_release.download(artifact, destination, producer)
        bundles = list(attestations.iterdir())
        if len(bundles) != 1:
            raise ReleaseError("Expected one unchanged native release attestation bundle")
        bundle = bundles[0]

        def attested(path):
            run("gh", "attestation", "verify", path, "--bundle", bundle, "--repo", REPOSITORY,
                "--source-digest", commit, "--source-ref", "refs/heads/main",
                "--signer-workflow", f"{REPOSITORY}/{hosted_release.CI_WORKFLOW}", "--deny-self-hosted-runners")

        manifest = stage / "release-manifest.json"
        attested(manifest)
        recorded = load(manifest)
        expected = native_payload(stage, version, commit)
        if any(recorded.get(key) != value for key, value in expected.items()):
            raise ReleaseError("Signed release manifest does not match the downloaded packages")
        for name in expected["files"]:
            attested(stage / name)
        shutil.copyfile(bundle, stage / "attestation.jsonl")
        stage.rename(output)
    print(f"Verified exact tested native release assets: {output}")
    print("Attach these files unchanged only after publication approval; keep client baselines private")


def browser_artifacts(run_id, output):
    """Download the browser archives of a successful exact-source release run. They have no attestation."""
    from local_browser import validate_output
    version, _ = packages()
    record, jobs, artifacts = hosted_run(run_id)
    artifact = hosted_release.job_artifact(record, jobs, artifacts, hosted_release.BROWSER)
    with new_output(output) as temporary:
        stage = temporary / "browser"
        hosted_release.download(artifact, stage, hosted_release.BROWSER)
        validate_output(stage, record["head_sha"], version)
        private_artifacts([stage])
        stage.rename(output)
    print(f"Verified exact hosted browser archives: {output}")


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
    commands.add_parser("native-baselines", help="prepare private digest-pinned CI baseline inputs; never upload").add_argument("--output", type=Path, required=True)
    commands.add_parser("seal-native", help="seal the exact tested native CI export; never upload").add_argument("directory", type=Path)
    evidence = commands.add_parser("release-evidence", help="select the exact tested package that this CI run may sign")
    evidence.add_argument("run", type=int)
    evidence.add_argument("package", type=int)
    for name, contents in (("native-artifacts", "tested native"), ("browser-artifacts", "browser")):
        hosted = commands.add_parser(name, help=f"download and verify the exact {contents} artifacts of a release run; never upload")
        hosted.add_argument("run", type=int)
        hosted.add_argument("--output", type=Path, required=True)
    local_command = commands.add_parser("local", help="resume a clean exact-source local release; never upload or dispatch")
    local_command.add_argument("baseline", type=version_argument)
    local_command.add_argument("--output", type=Path)
    local_command.add_argument("--commit", help="require this exact full candidate commit at HEAD")
    receipt = commands.add_parser("receipt", help="revalidate a completed local release without building")
    receipt.add_argument("directory", type=Path)
    receipt.add_argument("--commit", help="require this exact full candidate commit at HEAD")
    handoff = commands.add_parser("handoff", add_help=False, help="explicit separate signing handoff commands")
    handoff.add_argument("arguments", nargs=argparse.REMAINDER)
    handoff.add_argument("-h", "--help", action="store_true", dest="handoff_help")
    args = parser.parse_args()
    try:
        with locked():
            if args.command == "prepare":
                prepare(args.version)
                packages(args.version)
            elif args.command == "check":
                check(args.baseline)
            elif args.command in ("local", "receipt"):
                import local_release
                if args.command == "local":
                    local_release.local(args.baseline, args.output, args.commit)
                else:
                    record = local_release.validate_receipt(args.directory, args.commit)
                    print(f"Validated local release: {record['version']}, {record['commit']}")
            elif args.command == "handoff":
                import local_handoff
                return local_handoff.main(["--help"] if args.handoff_help else args.arguments)
            elif args.command == "native-baselines":
                native_baselines(args.output.resolve())
            elif args.command == "seal-native":
                seal_native(args.directory.resolve())
            elif args.command == "release-evidence":
                release_evidence(args.run, args.package)
            elif args.command == "native-artifacts":
                native_artifacts(args.run, args.output.resolve())
            elif args.command == "browser-artifacts":
                browser_artifacts(args.run, args.output.resolve())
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
    except (ReleaseError, OSError, ValueError, KeyError, tarfile.TarError, zipfile.BadZipFile, subprocess.SubprocessError) as error:
        print(f"Release failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.modules["release"] = sys.modules[__name__]
    sys.exit(main())
