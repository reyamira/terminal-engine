"""Publish with supported Cargo credentials and commands, bound to frozen checked archives.

Cargo must first reproduce every approved archive byte-for-byte without compiling. Publication reuses
that target directory and the same source/tools. A second digest check and independent public archive
verification detect any difference. Durable upload intents prevent ambiguous retries.
"""

from pathlib import Path
import re
import subprocess
import tempfile

import release as driver
from release_versions import parse_version


def require(condition, message):
    if not condition:
        raise driver.ReleaseError(message)


def frozen_archives(paths, version, commit):
    paths = list(paths.values()) if isinstance(paths, dict) else list(paths)
    records = {}
    suffix = f"-{version}.crate"
    for value in paths:
        path = Path(value)
        require(path.is_file() and not path.is_symlink() and path.name.endswith(suffix),
                "Crate must be a regular frozen versioned archive")
        name = path.name.removesuffix(suffix)
        require(name and name not in records, "Duplicate or empty crate identity")
        driver.archive_info(path, name, version, commit)
        records[name] = {"path": path, "sha256": driver.digest_file(path)}
    require(records, "No approved crates to publish")
    return records


def require_frozen(records):
    for name, record in records.items():
        path = record["path"]
        require(path.is_file() and not path.is_symlink() and driver.digest_file(path) == record["sha256"],
                f"Approved crate changed: {name}")


def snapshot(directory, commit):
    """Use a private exact-commit checkout, not an editor's live working tree."""
    source = directory / "source"
    subprocess.run(["git", "-c", "core.hooksPath=/dev/null", "clone", "--shared", "--no-checkout",
                    str(driver.ROOT), str(source)], check=True)
    subprocess.run(["git", "-c", "core.hooksPath=/dev/null", "-C", str(source), "checkout", "--detach", commit],
                   check=True)
    # Cargo can update its Git index, but cannot write tracked source files by accident.
    tracked = subprocess.check_output(["git", "-C", str(source), "ls-files", "-z"]).split(b"\0")
    for relative in filter(None, tracked):
        path = source / relative.decode()
        if not path.is_symlink():
            path.chmod(path.stat().st_mode & ~0o222)
    return source


def prepare(records, version, commit, target, source):
    """Use the same official Cargo packaging path as the checked registry products; never build."""
    from registry_packages import package
    generated = {crate.record["name"]: crate.archive for crate in package(target, root=source)}
    require(set(generated) == set(records), "Cargo publication package set differs from frozen archives")
    for name, path in generated.items():
        driver.archive_info(path, name, version, commit)
        require(driver.digest_file(path) == records[name]["sha256"],
                f"Cargo would publish different bytes: {name}; no upload started")
    return generated


def require_generated(generated, records):
    for name, path in generated.items():
        require(path.is_file() and not path.is_symlink() and driver.digest_file(path) == records[name]["sha256"],
                f"Cargo publication archive differs from frozen bytes: {name}")


def publish_archives(paths, version, commit, *, state_directory, guard, read_only=False):
    """Reconcile exact archives, then use official Cargo only for never-attempted missing packages."""
    parse_version(version)
    require(re.fullmatch(r"[0-9a-f]{40}", commit), "Expected exact crate commit")
    records = frozen_archives(paths, version, commit)
    identity = {"schema": 1, "version": version, "commit": commit,
                "archives": {name: record["sha256"] for name, record in sorted(records.items())}}
    state_path = Path(state_directory) / "crate-publication.json"
    state = driver.load(state_path) if state_path.exists() else {**identity, "packages": {}}
    require(all(state.get(key) == value for key, value in identity.items()), "Crate publication receipt differs")
    missing = []
    for name, record in records.items():
        if driver.published(name, version, commit, record["sha256"]):
            state["packages"][name] = "verified"
        elif state["packages"].get(name):
            raise driver.ReleaseError(f"{name}: previous upload is not visible; refuse ambiguous replay")
        else:
            missing.append(name)
    if read_only:
        return {**identity, "packages": state["packages"], "complete": not missing}
    driver.save(state_path, state)
    if missing:
        guard()
        require_frozen(records)
        with tempfile.TemporaryDirectory(prefix="terminal-engine-cargo-publication-") as directory:
            source = snapshot(Path(directory), commit)
            target = Path(directory) / "target"
            generated = prepare(records, version, commit, target, source)
            guard()
            require_frozen(records)
            require_generated(generated, records)
            state["packages"].update(dict.fromkeys(missing, "upload-started"))
            driver.save(state_path, state)
            # Cargo owns credential providers, registry settings, dependency ordering and upload semantics.
            # The coordinator repeats its exact-source/current-tip/actor guard immediately before mutation.
            guard()
            try:
                from registry_packages import run
                run("cargo", "publish", "--registry", "crates-io", "--locked", "--no-verify",
                    *(part for name in missing for part in ("-p", name)), cwd=source, offline=False, target=target)
            finally:
                require_frozen(records)
                require_generated(generated, records)
        for name in missing:
            require(driver.published(name, version, commit, records[name]["sha256"]),
                    f"{name}: upload is not visible; resume only to reconcile")
            state["packages"][name] = "verified"
            driver.save(state_path, state)
    return {**identity, "packages": state["packages"], "complete": True}
