"""Add license texts, required sources and SHA256SUMS to a browser package directory.

Usage: python3 notices.py {base|webgpu|host} DIR
"""

import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys

BROWSER = Path(__file__).resolve().parent
ROOT = BROWSER.parents[1]
sys.path.insert(0, str(ROOT / "crates/c"))
from native_package import EMBEDDED_NOTICES, NATIVE, NATIVE_COMPONENTS, rust_notices

WASM = (BROWSER / "Cargo.toml", "wasm32-unknown-unknown")
HOST = (BROWSER / "host/Cargo.toml", "x86_64-unknown-linux-gnu")
# The Cargo builds inside each package. The host embeds the base module.
BUILDS = {
    "base": [WASM],
    "webgpu": [(*WASM, "--features", "webgpu")],
    "host": [WASM, (*HOST, "--features", "bundled-assets,iroh")],
}
# Components of the C SDK's VT library that a package does not link. Ghostty's WASM
# build has no SIMD code, and only the WebGPU module uses the runtime's math functions.
# The host links the same VT library as the C SDK.
NO_SIMD = {"Highway", "simdutf", "simdutf CPU detection"}
GO_MATH = "Go math in the Zig standard library"
NOT_LINKED = {
    "base": NO_SIMD | {GO_MATH, "musl math in the Zig compiler runtime"},
    "webgpu": NO_SIMD | {GO_MATH},
    "host": set(),
}


def cargo_packages(builds):
    packages = {}
    for manifest, platform, *features in builds:
        metadata = json.loads(subprocess.check_output(
            ["cargo", "metadata", "--locked", *features, "--format-version=1",
             "--filter-platform", platform, "--manifest-path", str(manifest)], cwd=ROOT))
        packages.update((package["id"], package) for package in metadata["packages"])
    return [packages[key] for key in sorted(packages)]


def linked_crates(builds):
    """Return the (name, version) of each crate in the normal dependency graph."""
    linked = set()
    for manifest, platform, *features in builds:
        tree = subprocess.check_output(
            ["cargo", "tree", "--locked", *features, "--target", platform, "--edges", "normal",
             "--prefix", "none", "--format", "{p}", "--manifest-path", str(manifest)], cwd=ROOT, text=True)
        for line in filter(None, tree.splitlines()):
            name, version = line.split()[:2]
            linked.add((name, version.removeprefix("v")))
    return linked


def embedded_files(package):
    """Map the notices of code that a crate includes from other projects."""
    source = Path(package["manifest_path"]).parent
    return {notice.name if isinstance(notice, Path) else notice: source / notice
            for notice in EMBEDDED_NOTICES.get(package["name"], ())}


def license_files(package):
    """Map each notice path in the package to its source file."""
    source = Path(package["manifest_path"]).parent
    if not package["source"]:
        # The root license files cover local crates, except derivatives of other projects.
        if not (source / "UPSTREAM").is_file():
            return {}
        return {path.name: path for path in sorted(source.iterdir())
                if path.is_file() and path.name.startswith(("LICENSE", "NOTICE", "UPSTREAM"))}
    paths = {path for path in source.rglob("*") if path.is_file()
             and path.name.lower().startswith(("license", "copying", "copyright", "notice"))}
    if package["license_file"]:
        paths.add(source / package["license_file"])
    if paths:
        return {str(path.relative_to(source)): path for path in sorted(paths)}
    if package["name"] == "harfrust":
        # The crate omits its MIT notice. This copy comes from its release commit.
        return {"LICENSE-MIT": BROWSER / "licenses/HARFRUST-MIT"}
    if package["license"] in ("MIT OR Apache-2.0", "Apache-2.0"):
        # The crate ships only the SPDX declaration. Distribute it under the Apache option.
        return {"LICENSE-APACHE": ROOT / "LICENSE-APACHE"}
    sys.exit(f"No license text found for {package['id']}; collect its notices before packaging")


def collect(destination, kind):
    for name in ("LICENSE-MIT", "LICENSE-APACHE"):
        shutil.copyfile(ROOT / name, destination / name)
    licenses = destination / "licenses"
    shutil.rmtree(licenses, ignore_errors=True)
    (licenses / "native").mkdir(parents=True)
    shutil.copyfile(NATIVE / "licenses/NOTICE", licenses / "native/NOTICE")
    for component, texts in NATIVE_COMPONENTS.items():
        if component not in NOT_LINKED[kind]:
            for path in texts:
                shutil.copyfile(path, licenses / "native" / path.name)
    shutil.copytree(ROOT / "resources/ghostty/licenses", licenses / "resources")
    for path in (ROOT / "resources/ghostty").glob("NOTICE*.txt"):
        shutil.copyfile(path, licenses / path.name)
    if kind == "webgpu":
        # The npm package always contains both modules, so it stores this large text once.
        rust = "Rust standard library notices are in ../../pkg/licenses/rust/.\n"
    else:
        rust = "Rust standard library notices are in rust/.\n"
        (licenses / "rust").mkdir()
        for path in rust_notices():
            shutil.copyfile(path, licenses / "rust" / path.name)
    inventory = []
    sources = []
    linked = linked_crates(BUILDS[kind])
    for package in cargo_packages(BUILDS[kind]):
        row = {key: package[key] for key in ("name", "version", "source", "license", "repository")}
        inventory.append(row)
        name = f"{package['name']}-{package['version']}"
        files = license_files(package)
        if (package["name"], package["version"]) in linked:
            files.update(embedded_files(package))
        if not files:
            continue
        for relative, path in files.items():
            output = licenses / "cargo" / name / relative
            output.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(path, output)
        row["notices"] = list(files)
        if "MPL" in (package["license"] or ""):
            shutil.copytree(Path(package["manifest_path"]).parent, licenses / "sources" / name,
                            ignore=shutil.ignore_patterns(".git", "target"))
            sources.append(f"{name}: corresponding Source Code Form is included in sources/{name}/ "
                           "under its original license.\n")
    (licenses / "cargo-inventory.json").write_text(json.dumps(inventory, indent=2) + "\n")
    (licenses / "SOURCE-AVAILABILITY.txt").write_text(
        "Cargo MPL corresponding sources, when present, are included below.\n" + "".join(sources)
        + "Native pinned source locations and terms are recorded in native/NOTICE.\n"
        + "native/NOTICE also describes optional renderer inputs. This package does not link them.\n"
        + rust + "System libraries and fonts are not included. Review their separate redistribution terms.\n")


def checksums(directory):
    sums = directory / "SHA256SUMS"
    sums.write_text("".join(
        f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.relative_to(directory).as_posix()}\n"
        for path in sorted(directory.rglob("*")) if path.is_file() and path != sums))


if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.argv[1] not in BUILDS:
        sys.exit(__doc__)
    package_dir = Path(sys.argv[2])
    collect(package_dir, sys.argv[1])
    checksums(package_dir)
