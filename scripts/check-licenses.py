#!/usr/bin/env python3
"""Compare offline, all-feature Cargo licensing and local notices with a reviewed inventory.

No build, downloads, SPDX compatibility decision, or vulnerability audit occurs.
Use --inventory to emit a candidate inventory; review changes before replacing
scripts/license-inventory.json. Requires Python 3.11+ and cached Cargo sources.
"""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parent.parent
BASELINE = ROOT / "scripts/license-inventory.json"


def packages_for(directory):
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--offline", "--locked", "--all-features",
         "--format-version", "1"], cwd=directory, text=True))
    packages = {(p["name"], p["version"], p.get("source")): p
                for p in metadata["packages"]}
    locked = tomllib.loads((directory / "Cargo.lock").read_text())["package"]
    rows = []
    for entry in locked:
        key = (entry["name"], entry["version"], entry.get("source"))
        # Standalone test tools are local inputs, not third-party dependencies.
        if directory != ROOT and key[2] is None:
            packages.pop(key)
            continue
        package = packages.pop(key, None)
        if package is None:
            raise ValueError(f"Locked package absent from all-feature metadata: {key}")
        if not package.get("license"):
            raise ValueError(f"Missing license expression; review license_file: {key}")
        if package.get("license_file"):
            license_file = Path(package["license_file"])
            if not license_file.is_absolute():
                license_file = Path(package["manifest_path"]).parent / license_file
            if not license_file.is_file():
                raise ValueError(f"Missing declared license file: {key}")
        rows.append([*key, entry.get("checksum"), package["license"]])
    if packages:
        raise ValueError("Metadata contains packages absent from Cargo.lock")
    return rows


def inventory(distribution=False):
    rows = packages_for(ROOT)
    if distribution:
        sys.dont_write_bytecode = True
        from release_versions import CONSUMERS

        seen = {tuple(row[:3]): row for row in rows}
        for path in CONSUMERS:
            for row in packages_for(ROOT / path):
                key = tuple(row[:3])
                if seen.setdefault(key, row) != row:
                    raise ValueError(f"Conflicting checksum or license for {key} in {path}")
        rows = list(seen.values())
    # These sources are outside Cargo's registry licensing metadata.
    paths = set(ROOT.glob("LICENSE*"))
    for directory in ("crates", "resources/ghostty"):
        for path in (ROOT / directory).rglob("*"):
            # npm prepack copies notices here. The SDK archive check verifies those copies.
            if any(path.is_relative_to(ROOT / "crates/wasm/example" / name) for name in ("pkg", "pkg-webgpu")):
                continue
            if {"dist", "target", "node_modules"}.intersection(path.relative_to(ROOT).parts):
                continue
            if path.is_file() and (path.name.startswith(("LICENSE", "NOTICE", "UPSTREAM"))
                                   or "licenses" in path.parts):
                paths.add(path)
    paths.add(ROOT / "crates/native/libghostty-vt-sys/native/inputs.rs")
    paths.update(ROOT / "resources/terminal-engine" / name
                 for name in ("bash.sh", "fish/vendor_conf.d/terminal-engine.fish", "zsh/.zshenv"))
    paths.add(ROOT / "resources/ghostty/shell-integration/fish/vendor_conf.d/ghostty-shell-integration.fish")
    notices = {str(path.relative_to(ROOT)): hashlib.sha256(path.read_bytes()).hexdigest()
               for path in sorted(paths)}
    return {"schema": 1,
            "package_columns": ["name", "version", "source", "checksum", "license"],
            "packages": sorted(rows, key=lambda row: (row[0], row[1], row[2] or "")),
            "notice_sha256": notices}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--inventory", action="store_true",
                        help="emit current inventory instead of comparing it")
    parser.add_argument("--distribution", action="store_true",
                        help="include independently locked consumers in --inventory")
    args = parser.parse_args()
    if args.distribution and not args.inventory:
        parser.error("--distribution requires --inventory; the reviewed baseline covers the root workspace")
    try:
        current = inventory(args.distribution)
        if args.inventory:
            print(json.dumps(current, indent=2))
        elif current != json.loads(BASELINE.read_text()):
            print("License inventory changed. Review --inventory against "
                  "scripts/license-inventory.json; do not approve automatically.", file=sys.stderr)
            return 1
        else:
            print(f"License inventory matches: {len(current['packages'])} locked packages; "
                  f"{len(current['notice_sha256'])} local notice/input files.")
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"License inventory failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
