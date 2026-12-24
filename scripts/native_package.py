#!/usr/bin/env python3
"""Record native SDK identity and collect the notices for one shared library.

`prepare` writes BUILD.json, project licenses and notices/ for one library.
`stamp` adds the source commit to the record of a library that a build without Git data made.
`version` checks an SDK prefix against this checkout and prints its version.
`finish` checks the glibc requirement and writes SHA256SUMS for an SDK prefix.
`checksum` writes FILE.sha256 beside each package.
`normalize` rewrites a ZIP package with sorted entries and one timestamp.
Requires Python 3.11+, the Rust toolchain and cached Cargo sources. Never downloads.
"""

import argparse
import ctypes
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import struct
import subprocess
import sys
import sysconfig
import tempfile
import time
import tomllib
import zipfile

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from package_files import ROOT, checksums

SDK = ROOT / "crates/c"
BINDINGS = ROOT / "crates/bindings"
NATIVE = ROOT / "crates/native/libghostty-vt-sys"
GLIBC_LIMIT = "2.39"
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
# These published crates declare only MIT and omit its text.
CRATE_NOTICES = {
    ("block2", "0.6.2"): LICENSES / "OBJC2-MIT",
    ("genawaiter", "0.99.1"): LICENSES / "GENAWAITER-MIT",
    ("objc2", "0.6.5"): LICENSES / "OBJC2-MIT",
    ("objc2-encode", "4.1.0"): LICENSES / "OBJC2-MIT",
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
# Only typed settings belong in public provenance. Free-form flags can contain
# source roots, credentials, compiler wrapper paths, or linker search directories.
COMPILER_FLAG_VARIABLES = ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CFLAGS", "CXXFLAGS")
PROFILE_SETTINGS = {
    "OPT_LEVEL": r"[0-3sz]",
    "LTO": r"true|false|off|thin|fat",
    "DEBUG": r"[0-2]|true|false|none|limited|full|line-tables-only",
    "SPLIT_DEBUGINFO": r"off|packed|unpacked",
    "STRIP": r"true|false|none|debuginfo|symbols",
    "DEBUG_ASSERTIONS": r"true|false",
    "OVERFLOW_CHECKS": r"true|false",
    "PANIC": r"unwind|abort",
    "CODEGEN_UNITS": r"[0-9]+",
    "INCREMENTAL": r"true|false",
}
PUBLIC_BUILD_SETTINGS = {
    **{f"CARGO_PROFILE_RELEASE_{prefix}{name}": re.compile(pattern)
       for prefix in ("", "BUILD_OVERRIDE_") for name, pattern in PROFILE_SETTINGS.items()},
    "LIBGHOSTTY_VT_SYS_OPTIMIZE": re.compile(r"Debug|ReleaseSafe|ReleaseFast|ReleaseSmall"),
    "LIBGHOSTTY_VT_SYS_CPU": re.compile(r"[A-Za-z0-9_][A-Za-z0-9_.+-]*"),
    "TERMINAL_ENGINE_GLIBC": re.compile(r"[0-9]+\.[0-9]+"),
    "TE_SDK_COMPAT_BUILD": re.compile(r"[01]"),
    "TE_NATIVE_BUILD_EPOCH": re.compile(r"[0-9]+"),
}


def output(*command):
    return subprocess.check_output(list(map(str, command)), cwd=ROOT, text=True)


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def sdk_version():
    return tomllib.loads((SDK / "Cargo.toml").read_text())["package"]["version"]


def sdk_is_stable(version):
    """The first final version after the preview cutoff starts the stable contract."""
    from release_versions import parse_version
    release = parse_version(version)
    policy = json.loads((SDK / "abi-policy.json").read_text())
    return release[3] is None and release[:3] > parse_version(policy["stable_after"])[:3]


def sdk_archive_name(version, feature="directory"):
    from release_versions import parse_version
    parse_version(version)
    if feature not in ("", "remote", "device", "directory"):
        raise ValueError(f"Unknown native SDK feature set: {feature}")
    status = "" if sdk_is_stable(version) else "-preview"
    return f"terminal-engine-c-{version}{status}-x86_64-unknown-linux-gnu{('-' + feature) if feature else ''}.tar.gz"


def rust_host():
    return re.search(r"^host: (.+)$", output("rustc", "-vV"), re.M)[1]


def numeric(version):
    return tuple(map(int, version.split(".")))


def glibc_requirement(path):
    """Return the newest glibc symbol version an ELF file needs, or None for musl."""
    versions = re.findall(r"Name: GLIBC_([0-9.]+)", output("readelf", "-VW", path.resolve()))
    return max(versions, key=numeric, default=None)


def cross_target(library, triple):
    """Inspect a foreign library without loading or executing target code."""
    targets = {
        f"{arch}-{suffix}": (system, arch, libc)
        for arch in ("x86_64", "aarch64")
        for suffix, system, libc in (
            ("unknown-linux-gnu", "linux", "gnu"),
            ("unknown-linux-musl", "linux", "musl"),
            ("apple-darwin", "darwin", None))
    }
    if triple not in targets:
        raise ValueError(f"Unsupported native SDK target: {triple}")
    system, arch, libc = targets[triple]
    target = {"os": system, "architecture": arch, "platform": triple,
              "library_sha256": sha256(library)}
    with library.open("rb") as stream:
        header = stream.read(32)
        if system == "linux":
            if len(header) != 32 or header[:6] != b"\x7fELF\x02\x01":
                raise ValueError("Expected a little-endian ELF64 shared library")
            kind, cpu = struct.unpack_from("<HH", header, 16)
            if kind != 3 or cpu != {"x86_64": 62, "aarch64": 183}[arch]:
                raise ValueError(f"Native library does not match {triple}")
            dynamic = output("readelf", "-dW", library.resolve())
            needed = re.findall(r"\(NEEDED\).*\[([^\]]+)\]", dynamic)
            required = glibc_requirement(library)
            if (libc == "gnu" and (not required or "libc.so.6" not in needed)
                    or libc == "musl" and (
                        # GCC records the musl loader and Zig records libc.so. The loader satisfies both.
                        required or not any("musl" in name or name == "libc.so" for name in needed))):
                raise ValueError(f"Native library libc does not match {triple}")
            if re.search(r"\((?:RPATH|RUNPATH)\)", dynamic):
                raise ValueError("Native library must not use a runtime search path")
            symbols = output("readelf", "--dyn-syms", "--wide", library.resolve())
            exports = {line.split()[-1].split("@")[0] for line in symbols.splitlines()
                       if len(line.split()) >= 8 and line.split()[6] != "UND"}
            required_exports = set(re.findall(r"^\s+(te_\w+);", (SDK / "exports.map").read_text(), re.M))
            if not required_exports.issubset(exports):
                raise ValueError(f"Native library is missing C exports: {sorted(required_exports - exports)}")
            target["minimum_glibc"] = required
        else:
            if len(header) != 32 or header[:4] != b"\xcf\xfa\xed\xfe":
                raise ValueError("Expected a thin little-endian Mach-O 64-bit library")
            cpu, _, kind, count = struct.unpack_from("<IIII", header, 4)
            if kind != 6 or cpu != {"x86_64": 0x01000007, "aarch64": 0x0100000C}[arch]:
                raise ValueError(f"Native library does not match {triple}")
            minimums = []
            for _ in range(count):
                command = stream.read(8)
                if len(command) != 8:
                    raise ValueError("Truncated Mach-O load command")
                kind, size = struct.unpack("<II", command)
                if size < 8 or size > library.stat().st_size - stream.tell() + 8:
                    raise ValueError("Invalid Mach-O load command size")
                data = stream.read(size - 8)
                if kind == 0x32 and len(data) >= 16:
                    platform_id, minimum = struct.unpack_from("<II", data)
                    if platform_id != 1:
                        raise ValueError("Expected a macOS deployment target")
                    minimums.append(minimum)
                elif kind == 0x24 and len(data) >= 8:
                    minimums.append(struct.unpack_from("<I", data)[0])
            if not minimums:
                raise ValueError("Native library does not declare a macOS deployment target")
            minimum = max(minimums)
            target["minimum_macos"] = f"{minimum >> 16}.{minimum >> 8 & 255}.{minimum & 255}"
    return target


def native_target(library):
    """Reject cross-target or unloadable libraries before assigning host package tags."""
    machine = platform.machine().lower()
    arch = {"amd64": "x86_64", "arm64": "aarch64"}.get(machine, machine)
    if arch not in ("x86_64", "aarch64") or struct.calcsize("P") != 8:
        raise ValueError("Only 64-bit x86_64 and aarch64 hosts are supported")
    with library.open("rb") as stream:
        header = stream.read(32)
    if sys.platform == "linux":
        if header[:6] != b"\x7fELF\x02\x01" or len(header) < 20:
            raise ValueError("Expected a little-endian ELF64 shared library")
        kind, cpu = struct.unpack_from("<HH", header, 16)
        if kind != 3 or cpu != {"x86_64": 62, "aarch64": 183}[arch]:
            raise ValueError("Native library does not match this host architecture")
    elif sys.platform == "darwin":
        # Fat binaries need slice-specific deployment metadata. Do not label them
        # as a host-only wheel or package without inspecting every slice.
        if header[:4] != b"\xcf\xfa\xed\xfe" or len(header) < 16:
            raise ValueError("Expected a thin little-endian Mach-O 64-bit library")
        cpu, _, kind = struct.unpack_from("<III", header, 4)
        if cpu != {"x86_64": 0x01000007, "aarch64": 0x0100000C}[arch] or kind != 6:
            raise ValueError("Native library does not match this host architecture")
    else:
        raise ValueError("Only Linux and macOS are supported")
    ctypes.CDLL(str(library.resolve()))
    if os.environ.get("_PYTHON_HOST_PLATFORM"):
        raise ValueError("_PYTHON_HOST_PLATFORM cannot relabel a host-native package")
    package_platform = sysconfig.get_platform()
    if sys.platform == "darwin":
        # Python can advertise an older deployment target or universal2.
        # This library only promises compatibility with this host.
        major, minor, *_ = platform.mac_ver()[0].split(".")
        if int(major) >= 11:
            minor = "0"  # PEP 425 macOS tags use major.0 since macOS 11.
        package_platform = f"macosx-{major}.{minor}-{'arm64' if arch == 'aarch64' else arch}"
    target = {"os": sys.platform, "architecture": arch, "platform": package_platform,
              "library_sha256": sha256(library)}
    if sys.platform == "linux":
        target["minimum_glibc"] = glibc_requirement(library)
    return target


def identify(library):
    """Ask the library for its version and features through a generated client."""
    suffix = {"linux": ".so", "darwin": ".dylib"}[sys.platform]
    with tempfile.TemporaryDirectory(prefix="terminal-engine-identity-") as temporary:
        client = Path(temporary)
        (client / f"libterminal_engine_bindings{suffix}").symlink_to(library.resolve())
        schema = client / "schema.json"
        output(sys.executable, "-I", SDK / "schema.py", "dump", library.resolve(), schema)
        output(sys.executable, "-I", BINDINGS / "python/generate.py", schema, client)
        return json.loads(output(
            sys.executable, "-I", "-B", "-c",
            "import sys; sys.path.insert(0, sys.argv[1]); "
            "import terminal_engine_bindings as te; print(te.native_build_info())", client))


def public_build_settings(environ):
    settings = {}
    for name, pattern in sorted(PUBLIC_BUILD_SETTINGS.items()):
        value = environ.get(name, "")
        if not value or (name, value) == ("TE_SDK_COMPAT_BUILD", "0"):
            continue
        if not pattern.fullmatch(value):
            raise ValueError(f"Unsupported public build setting: {name}")
        settings[name] = value
    flags = [name for name in COMPILER_FLAG_VARIABLES if environ.get(name)]
    return settings, flags


def source_record(profile):
    """Describe the inputs of a library that this checkout just built."""
    pins = dict(re.findall(r'^pub const (\w+): &str = "([^"]*)";',
                           (NATIVE / "native/inputs.rs").read_text(), re.M))
    commit = dirty = None
    # A source bundle has no revision, even when it is inside another repository.
    if (ROOT / ".git").exists():
        commit = output("git", "rev-parse", "HEAD").strip()
        dirty = bool(output("git", "status", "--porcelain", "--untracked-files=all"))
    settings, compiler_flags = public_build_settings(os.environ)
    return {
        "repository": "https://github.com/reyamira/terminal-engine",
        "commit": commit, "dirty": dirty,
        "cargo_lock_sha256": sha256(SDK / "Cargo.lock"),
        "ghostty_commit": pins["GHOSTTY_COMMIT"], "ghostty_archive_sha256": pins["ARCHIVE_SHA256"],
        "zig": pins["ZIG_VERSION"], "rustc": output("rustc", "--version").strip(),
        "cc": output(os.environ.get("CC") or "cc", "--version").splitlines()[0],
        "profile": profile, "settings": settings, "compiler_flags": compiler_flags,
    }


def linked_packages(features, host):
    """Return Cargo metadata for the crates and macros in this feature set and target."""
    selection = ["--manifest-path", SDK / "Cargo.toml", "--locked", "--offline",
                 "--features", ",".join(name for name in features if name != "local")]
    metadata = json.loads(output("cargo", "metadata", *selection, "--format-version=1",
                                 "--filter-platform", host))
    packages = {(package["name"], package["version"]): package for package in metadata["packages"]}
    # Metadata also contains build and test dependencies. The tree has the exact normal graph.
    linked = set()
    for line in output("cargo", "tree", *selection, "--target", host, "--edges", "normal",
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


def collect_notices(destination, version, features, target=None):
    host = target or rust_host()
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
    for package in linked_packages(features, host):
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
        "schema": 2, "version": version, "features": features, "target": host,
        "cargo": rows, "native": native, "rust": rust}, indent=2) + "\n")
    (notices / "REDISTRIBUTION.txt").write_text(
        "Keep the LICENSE files and this directory with the native library.\n\n"
        f"license-inventory.json lists the components for {host}\n"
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


def prepare(library, destination, origin=None, profile="release", target=None, features=None):
    """Write project licenses, notices and BUILD.json. Return the build record.

    Without an origin, this checkout just built the library. An origin inside an
    extracted SDK supplies its own record and notices. The source of any other
    library is unknown, so its record has no source.
    """
    version = sdk_version()
    destination.mkdir(parents=True, exist_ok=True)
    sdk = origin.resolve(strict=True).parent.parent if origin else None
    if sdk and (sdk / "BUILD.json").is_file():
        record = sdk_record(sdk, library)
        for name in ("LICENSE-MIT", "LICENSE-APACHE", "BUILD.json"):
            shutil.copyfile(sdk / name, destination / name)
        if (destination / "notices").exists():
            shutil.rmtree(destination / "notices")
        shutil.copytree(sdk / "notices", destination / "notices")
        return record
    if target and target != rust_host():
        if origin or features is None:
            raise ValueError("Foreign library preparation requires explicit features and a new source build")
        sys.path.insert(0, str(SDK))
        from schema import select
        identity = {"engine_version": version, "features": select(features)["features"]}
        target_record = cross_target(library, target)
    else:
        identity = identify(library)
        target_record = native_target(library)
        if target and target_record["os"] == "darwin":
            target_record["minimum_macos"] = cross_target(library, target)["minimum_macos"]
        if features is not None and identity["features"] != features:
            raise ValueError("Native library features differ from the requested features")
    if identity["engine_version"] != version:
        raise ValueError(f"Native library version {identity['engine_version']} "
                         f"does not match source version {version}")
    record = {"schema": 1, "name": "terminal-engine-c", "version": version,
              "features": identity["features"], "target": target_record,
              "source": None if origin else source_record(profile)}
    for name in ("LICENSE-MIT", "LICENSE-APACHE"):
        shutil.copyfile(ROOT / name, destination / name)
    collect_notices(destination, version, identity["features"], target)
    (destination / "BUILD.json").write_text(json.dumps(record, indent=2) + "\n")
    return record


def sdk_record(prefix, library=None):
    """Check that an SDK's record, library and pkg-config version agree with this checkout."""
    path = prefix / "BUILD.json"
    if not path.is_file():
        raise ValueError(f"{prefix} has no BUILD.json; build it with crates/c/package.sh")
    record = json.loads(path.read_text())
    if library is None:
        name = "libterminal_engine_interop.dylib" if record["target"]["os"] == "darwin" else "libterminal_engine_interop.so.1"
        library = prefix / "lib" / name
    if sha256(library) != record["target"]["library_sha256"]:
        raise ValueError(f"The native library does not match {path}")
    installed = re.search(r"^Version: (.+)$",
                          (prefix / "lib/pkgconfig/terminal-engine.pc").read_text(), re.M)[1]
    versions = {record["version"], installed, sdk_version()}
    if len(versions) != 1:
        raise ValueError(f"SDK, pkg-config and source versions differ: {sorted(versions)}")
    return record


def stamp(prefix, commit, dirty):
    """Record the revision whose sources produced the library. The build itself knows no commit.

    The caller must know that the sources of this revision and of the build are the same.
    """
    path = prefix / "BUILD.json"
    record = json.loads(path.read_text())
    source = record["source"]
    if not source or source["commit"] is not None or source["dirty"] is not None:
        raise ValueError("Only a fresh build record without a commit can be stamped")
    if not re.fullmatch(r"[0-9a-f]{40}", commit):
        raise ValueError("Expected a full lowercase commit ID")
    source["commit"], source["dirty"] = commit, dirty
    path.write_text(json.dumps(record, indent=2) + "\n")


def finish(prefix):
    for path in sorted([*(prefix / "bin").iterdir(), *(prefix / "lib").glob("*.so.*")]):
        required = glibc_requirement(path)
        if required and numeric(required) > numeric(GLIBC_LIMIT):
            raise ValueError(f"{path.name} needs glibc {required}; SDK archives allow at most {GLIBC_LIMIT}. "
                             "Build on an older system")
    checksums(prefix)


def write_zip(path, entries):
    """Write {name: bytes} in name order, with SOURCE_DATE_EPOCH for each entry."""
    timestamp = time.gmtime(int(os.environ.get("SOURCE_DATE_EPOCH", "315532800")))[:6]
    with zipfile.ZipFile(path, "w") as archive:
        for name, data in sorted(entries.items()):
            entry = zipfile.ZipInfo(name, timestamp)
            entry.create_system = 3
            entry.external_attr = 0o100644 << 16
            archive.writestr(entry, data, zipfile.ZIP_DEFLATED, 9)


def normalize(path):
    with zipfile.ZipFile(path) as archive:
        entries = {name: archive.read(name) for name in archive.namelist()}
    write_zip(path, entries)


def write_checksum(path):
    path.with_name(path.name + ".sha256").write_text(f"{sha256(path)}  {path.name}\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    command = commands.add_parser("prepare")
    command.add_argument("library", type=Path)
    command.add_argument("destination", type=Path)
    add_origin(command)
    command.add_argument("--target", help="newly built library's Rust target; foreign libraries are not executed")
    command.add_argument("--features", help="comma-separated full feature list for a new target build")
    for name in ("version", "finish"):
        commands.add_parser(name).add_argument("prefix", type=Path)
    command = commands.add_parser("stamp")
    command.add_argument("prefix", type=Path)
    command.add_argument("commit")
    command.add_argument("dirty", choices=("true", "false"))
    commands.add_parser("checksum").add_argument("files", nargs="+", type=Path)
    commands.add_parser("normalize").add_argument("file", type=Path)
    args = parser.parse_args()
    try:
        if args.command == "prepare":
            features = args.features.split(",") if args.features is not None else None
            prepare(args.library, args.destination, args.origin, args.profile, args.target, features)
        elif args.command == "version":
            print(sdk_record(args.prefix)["version"])
        elif args.command == "stamp":
            stamp(args.prefix, args.commit, args.dirty == "true")
        elif args.command == "finish":
            finish(args.prefix)
        elif args.command == "checksum":
            for path in args.files:
                write_checksum(path)
        else:
            normalize(args.file)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Native package failed: {error}\n")


def add_origin(parser):
    parser.add_argument("--from", dest="origin", type=Path, metavar="LIBRARY",
                        help="the existing library that was copied, instead of a new build")
    parser.add_argument("--profile", default="release", help="Cargo profile of a new build")


if __name__ == "__main__":
    main()
