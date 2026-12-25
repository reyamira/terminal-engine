#!/usr/bin/env python3
"""Record the identity of a native SDK and collect the notices of its shared library.

`finish SDK` completes a new SDK directory: BUILD.json, licenses, notices/ and SHA256SUMS.
`check SDK` compares an SDK with its own record and this checkout, and prints its version.
`limits FILE` rejects a shared library that Ubuntu 24.04 cannot load.
Requires Python 3.11+. `finish` also requires the Rust toolchain that built the library.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tomllib

SDK = Path(__file__).resolve().parent
ROOT = SDK.parents[1]
BINDINGS = ROOT / "crates/bindings"
NATIVE = ROOT / "crates/native/libghostty-vt-sys"
TARGET = "x86_64-unknown-linux-gnu"
LIBRARY = "libterminal_engine_interop.so.1"
# The newest symbol versions that Ubuntu 24.04 with GCC 13 provides.
SYMBOL_LIMITS = {"GLIBC": "2.39", "GLIBCXX": "3.4.32"}
NOTICE_NAME = re.compile(r"(?:un)?licen[cs]es?|copying|copyright|notice|patents", re.I)

LICENSES = BINDINGS / "licenses"
# Components in the static VT library. native/NOTICE also describes renderer inputs
# that this SDK never links, so their license texts do not belong in its packages.
NATIVE_COMPONENTS = {
    "Ghostty": [NATIVE / "licenses/GHOSTTY-MIT"],
    "Highway": [LICENSES / "HIGHWAY-BSD3"],
    "simdutf": [NATIVE / "licenses/SIMDUTF-MIT"],
    "simdutf CPU detection": [LICENSES / "SIMDUTF-ISADETECTION-BSD3"],
    "uucode": [NATIVE / "licenses" / name for name in ("UUCODE-MIT", "UUCODE-UTF8", "UNICODE-3.0")],
    "UTF-8 decoder in Ghostty": [NATIVE / "licenses/UUCODE-UTF8"],
    "X11 color names in Ghostty": [LICENSES / "X11-RGB"],
    "foot key tables in Ghostty": [LICENSES / "FOOT-MIT"],
    "Wuffs": [NATIVE / "licenses/WUFFS-MIT"],
    "Zig standard library and compiler runtime": [LICENSES / "ZIG-MIT"],
    "musl math in the Zig compiler runtime": [LICENSES / "MUSL-COPYRIGHT", LICENSES / "MUSL-MATH"],
    "Go math in the Zig standard library": [LICENSES / "GO-BSD3"],
}
# This published crate declares only MIT and omits its text.
CRATE_NOTICES = {
    ("genawaiter", "0.99.1"): LICENSES / "GENAWAITER-MIT",
}
# These crates contain code from other projects that their license files do not name.
# Relative paths are crate sources that carry the notice. A missing source stops
# packaging, so review the entry when a crate changes.
EMBEDDED_NOTICES = {
    "derive_more": ["src/as_dyn_error.rs"],
    "futures-channel": ["src/mpsc/queue.rs"],
    "icu_provider": ["src/marker.rs"],
    "polyval": [LICENSES / "BEARSSL-MIT"],
    "redb": ["src/tree_store/page_store/xxh3.rs"],
    "schemars": ["src/_private/regex_syntax.rs"],
    "seize": ["src/raw/tls/mod.rs", "src/raw/tls/thread_id.rs"],
    "sha1_smol": ["src/simd.rs"],
    "spin": ["src/barrier.rs"],
}


def output(*command):
    return subprocess.check_output(list(map(str, command)), cwd=ROOT, text=True)


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def sdk_version():
    return tomllib.loads((SDK / "Cargo.toml").read_text())["package"]["version"]


def numeric(version):
    return tuple(map(int, version.split(".")))


def symbol_requirement(path, family):
    """Return the newest symbol version of GLIBC or GLIBCXX that a library needs."""
    needed = re.findall(rf"Name: {family}_([0-9.]+)", output("readelf", "-VW", path.resolve()))
    return max(needed, key=numeric, default=None)


def check_limits(path):
    for family, limit in SYMBOL_LIMITS.items():
        required = symbol_requirement(path, family)
        if required and numeric(required) > numeric(limit):
            raise ValueError(f"{path.name} needs {family}_{required}; packages allow at most {limit}. "
                             "Build on an older system")
    if re.search(r"\((?:RPATH|RUNPATH)\)", output("readelf", "-dW", path.resolve())):
        raise ValueError(f"{path.name} must not use a library search path")


def source_record(profile):
    """Describe the inputs of a library that this checkout just built."""
    pins = dict(re.findall(r'^pub const (\w+): &str = "([^"]*)";',
                           (NATIVE / "native/inputs.rs").read_text(), re.M))
    # A release build runs in a copy without .git. scripts/build-release.sh names its commit, which has no changes.
    commit = os.environ.get("RELEASE_COMMIT") or None
    dirty = False if commit else None
    # A source bundle has no revision, even when it is inside another repository.
    if (ROOT / ".git").exists():
        # A container can run as another user than the owner of the checkout.
        git = ("git", "-c", f"safe.directory={ROOT}")
        commit = output(*git, "rev-parse", "HEAD").strip()
        dirty = bool(output(*git, "status", "--porcelain", "--untracked-files=all"))
    return {
        "repository": "https://github.com/reyamira/terminal-engine",
        "commit": commit, "dirty": dirty,
        "ghostty_commit": pins["GHOSTTY_COMMIT"], "ghostty_archive_sha256": pins["ARCHIVE_SHA256"],
        "zig": pins["ZIG_VERSION"], "rustc": output("rustc", "--version").strip(),
        "cc": output(os.environ.get("CC") or "cc", "--version").splitlines()[0],
        "profile": profile,
    }


def linked_packages(features):
    """Return Cargo metadata for the crates and macros in this feature set."""
    selection = ["--manifest-path", SDK / "Cargo.toml", "--locked",
                 "--features", ",".join(name for name in features if name != "local")]
    metadata = json.loads(output("cargo", "metadata", *selection, "--format-version=1",
                                 "--filter-platform", TARGET))
    packages = {(package["name"], package["version"]): package for package in metadata["packages"]}
    # Metadata also contains build and test dependencies. The tree has the exact normal graph.
    linked = set()
    for line in output("cargo", "tree", *selection, "--target", TARGET, "--edges", "normal",
                       "--prefix", "none", "--format", "{p}|{f}").splitlines():
        package, _, enabled = line.removesuffix(" (*)").partition("|")
        if not package:
            continue
        name, version = package.split()[:2]
        linked.add((name, version.removeprefix("v")))
        if name == "terminal-engine-vt-sys" and "offscreen" in enabled.split(","):
            raise ValueError("The native renderer is linked; add its components to NATIVE_COMPONENTS")
    return [packages[key] for key in sorted(linked)]


def crate_notices(package):
    """Return {packaged name: source file} and the selected license, if not all apply."""
    source = Path(package["manifest_path"]).parent
    if package["source"] is None:
        texts = {path.name: path for path in source.iterdir()
                 if path.name.startswith(("LICENSE", "NOTICE", "UPSTREAM"))}
        # The unpublished SDK crate uses the license files at the checkout root.
        return texts or {name: ROOT / name for name in ("LICENSE-APACHE", "LICENSE-MIT")}, None
    files = {}
    for path in source.rglob("*"):
        relative = path.relative_to(source)
        if (path.is_file() and path.suffix != ".rs"
                and not any(part.startswith(".") for part in relative.parts)
                and any(NOTICE_NAME.match(part) for part in relative.parts)):
            files[relative.as_posix()] = path
    if package["license_file"]:
        files[Path(package["license_file"]).name] = source / package["license_file"]
    name = package["name"]
    if (name, package["version"]) in CRATE_NOTICES:
        text = CRATE_NOTICES[name, package["version"]]
        files[text.name] = text
    alternatives = re.split(r"\s+OR\s+|\s*/\s*", package["license"] or "")
    permissive = [choice for choice in alternatives if not re.search(r"GPL|MPL", choice)]
    if not permissive:
        raise ValueError(f"{package['id']}: {package['license']} needs corresponding source in the package")
    selected = " OR ".join(permissive) if permissive != alternatives else None
    # Some dual-licensed crates publish only the expression, or only the notice of
    # code that they include. Distribute them under Apache-2.0.
    if "Apache-2.0" in alternatives and not any(
            re.search(r"Apache License|Permission is hereby granted", path.read_text(errors="replace"))
            for path in files.values()):
        files["LICENSE-APACHE"] = ROOT / "LICENSE-APACHE"
        selected = "Apache-2.0"
    if not files:
        raise ValueError(f"No license text found for {package['id']}; add it to CRATE_NOTICES")
    for notice in EMBEDDED_NOTICES.get(name, ()):
        files[notice.name if isinstance(notice, Path) else notice] = source / notice
    return files, selected


def rust_notices():
    """Find the notices for the Rust standard library, which every build links."""
    documents = Path(output("rustc", "--print", "sysroot").strip()) / "share/doc/rust"
    library = documents / "COPYRIGHT-library.html"
    if not library.is_file():
        raise ValueError(f"Missing {library}; use a Rust toolchain with its rustc component notices")
    text = library.read_text()
    # The toolchain's license directory also covers its compiler and documentation.
    return [library, *(path for path in sorted((documents / "licenses").glob("*.txt"))
                       if path.stem in text)]


def collect_notices(destination, version, features):
    notices = destination / "notices"
    if notices.exists():
        shutil.rmtree(notices)

    def add(source, relative):
        target = notices / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, target)
        return relative

    lock = tomllib.loads((SDK / "Cargo.lock").read_text())["package"]
    locked = {(entry["name"], entry["version"]): entry.get("checksum") for entry in lock}
    rows = []
    for package in linked_packages(features):
        name, number = package["name"], package["version"]
        files, selected = crate_notices(package)
        row = {"name": name, "version": number, "source": package["source"],
               "checksum": locked[name, number], "license": package["license"],
               "repository": package["repository"], "authors": package["authors"],
               "notices": [add(files[key], f"cargo/{name}-{number}/{key}") for key in sorted(files)]}
        if selected:
            row["selected_license"] = selected
        rows.append(row)
    native = [{"name": name, "notices": [add(path, f"native/{path.name}") for path in paths]}
              for name, paths in NATIVE_COMPONENTS.items()]
    rust = [add(path, f"rust/{path.name}") for path in rust_notices()]
    add(NATIVE / "licenses/NOTICE", "native/NOTICE")
    resources = ROOT / "resources/ghostty"
    add(resources / "NOTICE.txt", "NOTICE.txt")
    for path in sorted((resources / "licenses").iterdir()):
        add(path, f"resources/{path.name}")
    (notices / "license-inventory.json").write_text(json.dumps({
        "schema": 2, "version": version, "features": features, "target": TARGET,
        "cargo": rows, "native": native, "rust": rust}, indent=2) + "\n")
    (notices / "REDISTRIBUTION.txt").write_text(
        "Keep the LICENSE files and this directory with the native library.\n\n"
        f"license-inventory.json lists the components for {TARGET}\n"
        f"with these features: {', '.join(features)}. It includes procedural macros.\n"
        "It does not include build tools or test dependencies.\n\n"
        "cargo/      Notices from each locked Rust crate. A source file in this directory\n"
        "            carries the notice of code that the crate includes from another project.\n"
        "            If that notice offers Apache-2.0, LICENSE-APACHE has its text.\n"
        "native/     Notices for the native terminal library and the Zig runtime.\n"
        "            native/NOTICE records source pins. It also describes optional renderer\n"
        "            inputs. This SDK does not link them.\n"
        "resources/  Notices for the embedded shell and terminal resources.\n"
        "rust/       Notices for the Rust standard library.\n\n"
        "A row with selected_license uses that alternative of its license expression.\n"
        "The native code also contains LLVM libc++ header code. Libraries linked with Zig also\n"
        "contain LLVM libunwind. The LLVM exception to their Apache-2.0 license removes the\n"
        "notice requirement for compiled code.\n"
        "System libraries are not included. This record is not legal advice.\n")


def record_build(library, destination, features, profile="release"):
    """Write BUILD.json, licenses and notices for a library that this checkout just built."""
    destination.mkdir(parents=True, exist_ok=True)
    version = sdk_version()
    record = {
        "schema": 1, "name": "terminal-engine-c", "version": version, "features": features,
        "target": {"os": "linux", "architecture": "x86_64", "platform": "linux-x86_64",
                   "library_sha256": sha256(library),
                   "minimum_glibc": symbol_requirement(library, "GLIBC")},
        "source": source_record(profile),
    }
    for name in ("LICENSE-MIT", "LICENSE-APACHE"):
        shutil.copyfile(ROOT / name, destination / name)
    collect_notices(destination, version, features)
    (destination / "BUILD.json").write_text(json.dumps(record, indent=2) + "\n")
    return record


def check_sdk(sdk):
    """Check that an SDK's record, library and pkg-config version agree with this checkout."""
    path = sdk / "BUILD.json"
    if not path.is_file():
        raise ValueError(f"{sdk} has no BUILD.json; extract an archive of crates/c/package.sh")
    record = json.loads(path.read_text())
    if sha256(sdk / "lib" / LIBRARY) != record["target"]["library_sha256"]:
        raise ValueError(f"The native library does not match {path}")
    installed = re.search(r"^Version: (.+)$",
                          (sdk / "lib/pkgconfig/terminal-engine.pc").read_text(), re.M)[1]
    versions = {record["version"], installed, sdk_version()}
    if len(versions) != 1:
        raise ValueError(f"SDK, pkg-config and source versions differ: {sorted(versions)}")
    return record


def copy_record(sdk, destination):
    """Give a language package the record, licenses and notices of its SDK."""
    record = check_sdk(sdk)
    destination.mkdir(parents=True, exist_ok=True)
    for name in ("BUILD.json", "LICENSE-MIT", "LICENSE-APACHE"):
        shutil.copyfile(sdk / name, destination / name)
    if (destination / "notices").exists():
        shutil.rmtree(destination / "notices")
    shutil.copytree(sdk / "notices", destination / "notices")
    return record


def finish(sdk):
    library = sdk / "lib" / LIBRARY
    check_limits(library)
    record_build(library, sdk, json.loads((sdk / "schema.json").read_text())["features"])
    files = sorted(path for path in sdk.rglob("*") if path.is_file())
    (sdk / "SHA256SUMS").write_text("".join(
        f"{sha256(path)}  {path.relative_to(sdk).as_posix()}\n" for path in files))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("command", choices=("finish", "check", "limits"))
    parser.add_argument("path", type=Path)
    args = parser.parse_args()
    try:
        if args.command == "finish":
            finish(args.path)
        elif args.command == "check":
            print(check_sdk(args.path)["version"])
        else:
            check_limits(args.path)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Native package failed: {error}\n")


if __name__ == "__main__":
    main()
