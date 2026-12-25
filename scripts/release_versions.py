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


def workspace():
    root = ROOT / "Cargo.toml"
    members = tomllib.loads(root.read_text())["workspace"]["members"]
    paths = [root, *(ROOT / member / "Cargo.toml" for member in members)]
    return {path: tomllib.loads(path.read_text()) for path in paths}


def checkout_documentation(version):
    """Update checkout descriptions, never published installs or historical examples."""
    paths = ("README.md", "docs/distribution.md", "docs/rendering.md",
             "crates/native/libghostty-vt/README.md", "crates/native/libghostty-vt-sys/README.md")
    edits = {}
    for relative in paths:
        path = ROOT / relative
        text = re.sub(r'(?m)^(All eight workspace packages target `)' + VERSION_PATTERN + r'(?=`)',
                      lambda match: match[1] + version, path.read_text())
        text = re.sub(
            r'(?m)^((?:The engine uses|This is|Package) `terminal-engine-(?:glyphon|vt|vt-sys)` )'
            + VERSION_PATTERN + r'(?=[\s,]|$)', lambda match: match[1] + version, text)
        if relative == "crates/native/libghostty-vt/README.md":
            text = re.sub(
                r'(?m)^(libghostty-vt = \{ package = "terminal-engine-vt", path = "[^"]+", version = "=)'
                + VERSION_PATTERN + '"', lambda match: match[1] + version + '"', text)
        edits[path] = text
    return edits


def published_documentation(version, edits=None):
    """Advance current install examples after publication, preserving older examples."""
    if parse_version(version)[3] is not None:
        raise ValueError("Public install examples require a stable published version")
    if edits is None:
        edits = {}
    readme = ROOT / "README.md"
    text = edits[readme] if readme in edits else readme.read_text()
    current = re.search(r'^Registry examples and release links below use published version `('
                        + VERSION_PATTERN + r')`\.', text, re.MULTILINE)
    if current is None:
        raise ValueError("README.md must identify its published example version")
    previous = re.escape(current[1])
    for relative in ("README.md", "docs/embedding.md", "docs/remote.md",
                     "crates/native/libghostty-vt-sys/README.md"):
        path = ROOT / relative
        text = edits[path] if path in edits else path.read_text()
        text = re.sub(r'(published version `)' + previous + r'(?=`)',
                      lambda match: match[1] + version, text)
        text = re.sub(
            r'(?m)^(terminal-engine(?:-remote|-vt-sys)?\s*=\s*(?:\{ version = )?"=)'
            + previous + '"', lambda match: match[1] + version + '"', text)
        if relative == "README.md":
            text = re.sub(r'(github\.com/reyamira/terminal-engine/blob/v)' + previous + r'(?=/)',
                          lambda match: match[1] + version, text)
        edits[path] = text
    return edits


def prepare(version, published=None):
    # Package producers import only parse_version. Product declarations are not their input.
    from products import CONSUMERS, VERSIONED_CONSUMERS

    parse_version(version)
    if published is not None and parse_version(published)[3] is not None:
        raise ValueError("Public install examples require a stable published version")
    # Use a preserving TOML editor, not substitutions across unrelated pins.
    try:
        import tomlkit
    except ImportError:
        raise SystemExit("Install tomlkit to prepare a new version") from None

    manifests = workspace()
    names = {data["package"]["name"] for data in manifests.values()}
    edits = {}
    for path in (*manifests, *(ROOT / directory / "Cargo.toml" for directory in VERSIONED_CONSUMERS)):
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

    # The Node package has no version in source. Its producer writes the C SDK version.
    browser_npm = ROOT / "crates/wasm/package.json"
    browser_sdk = json.loads(browser_npm.read_text())
    browser_sdk["version"] = version
    edits[browser_npm] = json.dumps(browser_sdk, indent=2) + "\n"

    # Public examples and release links stay on a reviewed, published version.
    # Preparing a checkout is not evidence that its packages or tag exist publicly.
    edits.update(checkout_documentation(version))
    if published is not None:
        published_documentation(published, edits)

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
