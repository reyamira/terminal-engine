#!/usr/bin/env python3
"""Compare published Rust APIs without compiling or linking Ghostty."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys

sys.dont_write_bytecode = True  # Release helpers must not dirty the checkout.
import api_surface


ROOT = Path(__file__).resolve().parents[1]
VT = {"terminal-engine-vt", "terminal-engine-vt-sys"}
VT_FEATURES = ["kitty-graphics", "osc-context", "offscreen"]
CARGO = ["cargo", "+nightly"]


def packages(manifest, target):
    result = subprocess.check_output([
        *CARGO, "metadata", "--format-version=1", "--manifest-path", manifest,
        *(["--locked", "--no-deps"] if manifest == ROOT / "Cargo.toml" else ["--filter-platform", target]),
    ])
    return {p["name"]: p for p in json.loads(result)["packages"] if p["publish"] != []}


def baseline_manifest(directory, version, names, target):
    # Resolve a real registry consumer, not local workspace paths. Ask Cargo for
    # the *old* features: removed features matter, newly added ones don't exist.
    directory.mkdir(parents=True, exist_ok=True)
    manifest = directory / "Cargo.toml"
    (directory / "lib.rs").touch()
    header = '''[workspace]
[package]
name = "baseline-consumer"
version = "0.0.0"
edition = "2024"
[lib]
path = "lib.rs"
[dependencies]
'''
    manifest.write_text(header + ''.join(f'{name} = "={version}"\n' for name in names))
    published = packages(manifest, target)
    dependencies = []
    for name in names:
        old = published[name]
        if old["version"] != version or old["source"] != "registry+https://github.com/rust-lang/crates.io-index":
            raise SystemExit(f"expected {name} {version} from crates.io")
        features = VT_FEATURES if name in VT else sorted(old["features"])
        dependencies.append(f'{name} = {{ version = "={version}", default-features = false, features = {json.dumps(features)} }}\n')
    manifest.write_text(header + ''.join(dependencies))
    # Populate the lockfile with the optional dependencies before using --locked.
    packages(manifest, target)
    return manifest, published


def render(manifest, selected, destination, target, build, *, current):
    # DOCS_RS bypasses Zig in the sys crate. Keep both build directories private:
    # normal Cargo jobs must never see a native build script that skipped linking.
    env = dict(os.environ, DOCS_RS="1", CARGO_TARGET_DIR=str(build), CARGO_BUILD_BUILD_DIR=str(build))
    for name, package in selected.items():
        library = next(t["name"] for t in package["targets"] if "lib" in t["kind"])
        command = [*CARGO, "rustdoc", "--locked", "--lib", "--manifest-path", manifest,
                   "--target", target, "-p", name]
        if current:
            command += (["--no-default-features", "--features", ",".join(VT_FEATURES)]
                        if name in VT else ["--all-features"])
        # cargo-public-api treats private JSON items as public. Semver checks
        # need those items to reason about visibility and sealed public traits.
        for view, flags in (("public", []), ("semver", ["--document-private-items", "--document-hidden-items"])):
            subprocess.run([*command, "--", "-Zunstable-options", "--output-format=json", *flags],
                           check=True, env=env)
            output = destination / f"{name}.{view}.json"
            shutil.copyfile(build / target / "doc" / f"{library}.json", output.with_suffix(".tmp"))
            output.with_suffix(".tmp").replace(output)


def compare(version):
    target = subprocess.check_output(["rustc", "+nightly", "--print", "host-tuple"], text=True).strip()
    root = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target/graphics")).resolve() / "api-diff"
    reports = root / version
    reports.mkdir(parents=True, exist_ok=True)
    current = packages(ROOT / "Cargo.toml", target)
    key = hashlib.sha256(Path(__file__).read_bytes())
    key.update(subprocess.check_output(["rustc", "+nightly", "-Vv"]))
    key.update(json.dumps([target, sorted(current), {k: v for k, v in os.environ.items()
                          if k.endswith(("RUSTFLAGS", "RUSTDOCFLAGS"))}], sort_keys=True).encode())
    baseline = reports / "baseline" / key.hexdigest()
    build = root / "metadata-build"
    # Group native crates separately so the engine cannot enable extra VT flags.
    for label, names in (("vt", sorted(VT)), ("all", sorted(current.keys() - VT))):
        if not all((baseline / f"{name}.{view}.json").is_file()
                   for name in names for view in ("public", "semver")):
            manifest, old = baseline_manifest(baseline / label, version, names, target)
            render(manifest, {name: old[name] for name in names}, baseline, target, build, current=False)
        else:
            print(f"Cached {version} baseline: {', '.join(names)}", flush=True)
    render(ROOT / "Cargo.toml", current, reports, target, build, current=True)
    failed = []
    for name in sorted(current):
        print(f"\nPublic API changes: {name} since {version}", flush=True)
        public = f"{name}.public.json"
        api_surface.report(baseline / public, reports / public, reports / f"{name}.surface.json")
        diff = subprocess.check_output([*CARGO, "public-api", "--color", "never", "--omit", "blanket-impls",
                                        "diff", baseline / public, reports / public])
        (reports / f"{name}.txt").write_bytes(diff)
        sys.stdout.buffer.write(diff)
        sys.stdout.flush()
        semver = f"{name}.semver.json"
        result = subprocess.run(["cargo", "semver-checks", "--baseline-rustdoc", baseline / semver,
                                 "--current-rustdoc", reports / semver])
        if result.returncode:
            failed.append(name)
    if failed:
        raise SystemExit(f"Semver checks failed: {', '.join(failed)}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline")
    args = parser.parse_args()
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", args.baseline):
        parser.error("expected a published X.Y.Z version")
    os.chdir(ROOT)
    compare(args.baseline)
