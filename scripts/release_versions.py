"""Prepare exact local package pins without upgrading third-party dependencies."""

import json
from pathlib import Path
import re
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parents[1]
VERSION_PATTERN = r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)(?:-rc\.[1-9][0-9]*)?"


def parse_version(value):
    """Return the numeric release and optional RC number for a canonical version."""
    if not re.fullmatch(VERSION_PATTERN, value):
        raise ValueError("Expected MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH-rc.N (N >= 1)")
    release, separator, candidate = value.partition("-rc.")
    return (*map(int, release.split(".")), int(candidate) if separator else None)

# Independently locked consumers of workspace crates, not frozen release fixtures.
CONSUMERS = (
    "scripts/iroh-lab", "scripts/patchbay", "crates/wasm", "crates/wasm/host",
    "crates/c", "crates/node", "fuzz", "examples/gpu-terminal",
)


def workspace():
    root = ROOT / "Cargo.toml"
    members = tomllib.loads(root.read_text())["workspace"]["members"]
    paths = [root, *(ROOT / member / "Cargo.toml" for member in members)]
    return {path: tomllib.loads(path.read_text()) for path in paths}


def prepare(version):
    parse_version(version)
    # Use a preserving TOML editor, not substitutions across unrelated pins.
    try:
        import tomlkit
    except ImportError:
        raise SystemExit("Install tomlkit to prepare a new version") from None

    manifests = workspace()
    names = {data["package"]["name"] for data in manifests.values()}
    node = ROOT / "crates/node"
    browser = ROOT / "crates/wasm"
    edits = {}
    for path in (*manifests, ROOT / "crates/c/Cargo.toml", node / "Cargo.toml", browser / "Cargo.toml",
                 browser / "host/Cargo.toml"):
        data = tomlkit.parse(path.read_text())
        data["package"]["version"] = version
        for table in [data, *data.get("target", {}).values()]:
            for section in ("dependencies", "dev-dependencies", "build-dependencies"):
                for name, dep in table.get(section, {}).items():
                    if isinstance(dep, dict) and "path" in dep:
                        if dep.get("package", name) not in names:
                            raise ValueError(f"Unexpected local dependency in {path}: {name}")
                        dep["version"] = "=" + version
        edits[path] = tomlkit.dumps(data)

    npm = node / "package.json"
    sdk = json.loads(npm.read_text())
    sdk["version"] = version
    for name in sdk["optionalDependencies"]:
        if name.startswith(sdk["name"] + "-"):
            sdk["optionalDependencies"][name] = version
    edits[npm] = json.dumps(sdk, indent=2) + "\n"
    npm_lock = node / "package-lock.json"
    lock = json.loads(npm_lock.read_text())
    lock["version"] = lock["packages"][""]["version"] = version
    lock["packages"][""]["optionalDependencies"] = dict(sorted(sdk["optionalDependencies"].items()))
    edits[npm_lock] = json.dumps(lock, indent=2) + "\n"

    browser_npm = browser / "package.json"
    browser_sdk = json.loads(browser_npm.read_text())
    browser_sdk["version"] = version
    edits[browser_npm] = json.dumps(browser_sdk, indent=2) + "\n"

    # Change only the current engine version, not historical or upstream versions.
    documentation = [ROOT / "README.md", *sorted((ROOT / "docs").glob("*.md")),
                     ROOT / "crates/native/libghostty-vt/README.md",
                     ROOT / "crates/native/libghostty-vt-sys/README.md"]
    for path in documentation:
        text = re.sub(r'All eight workspace packages target `' + VERSION_PATTERN + r'`',
                      f'All eight workspace packages target `{version}`', path.read_text())
        if path == ROOT / "README.md":
            text = re.sub(r'(github\.com/reyamira/terminal-engine/blob/v)' + VERSION_PATTERN + r'(?=/)',
                          lambda match: match[1] + version, text)
        text = re.sub(r'(`terminal-engine-(?:glyphon|vt|vt-sys)` )' + VERSION_PATTERN + r'(?=[\s,`]|$)',
                      lambda match: match[1] + version, text)
        text = re.sub(r'(?m)^(.*terminal-engine.*?"=)' + VERSION_PATTERN + '"',
                      lambda match: match[1] + version + '"', text)
        text = re.sub(r'(terminal-engine-node(?:-[a-z0-9]+)*-)' + VERSION_PATTERN + r'(?=\.tgz)',
                      lambda match: match[1] + version, text)
        # Release examples name the candidate first. Keep historical baselines intact.
        edits[path] = re.sub(
            r'(python3 scripts/release\.py (?:prepare|publish|verify) )' + VERSION_PATTERN + r'(?=\s|`|$)',
            lambda match: match[1] + version, text)

    # The reviewed inventory changes only for local versions, never new licenses or notices.
    path = ROOT / "scripts/license-inventory.json"
    inventory = json.loads(path.read_text())
    for row in inventory["packages"]:
        if row[0] in names and row[2] is None:
            row[1] = version
    edits[path] = json.dumps(inventory, indent=2) + "\n"
    for path, text in edits.items():
        if path.read_text() != text:
            path.write_text(text)
            print(f"Updated {path.relative_to(ROOT)}")

    # Cargo owns the lockfile format. Resolve only against cached dependencies.
    for directory in (ROOT, *(ROOT / path for path in CONSUMERS)):
        subprocess.run(["cargo", "metadata", "--offline", "--all-features", "--format-version=1"],
                       cwd=directory, stdout=subprocess.DEVNULL, check=True)
    print(f"Prepared {version}. Review and commit the candidate before the final check.")


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(description="Validate a stable or RC release version without changing files.")
    parser.add_argument("version", type=parse_version)
    parser.parse_args()
