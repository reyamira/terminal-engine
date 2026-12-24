"""Browser package identity, packed contents, and redistribution notices."""

import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import shutil
import subprocess
import tarfile
import tomllib

from package_files import ROOT

BROWSER = ROOT / "crates/wasm"
REQUIRED = {
    "package.json", "example/client.js", "example/client.d.ts", "example/connection.js",
    "example/local.js", "example/local.d.ts", "example/packed.js", "example/packed.d.ts",
    "example/screen.js", "example/text-mirror.js", "example/text-surface.js", "example/text-surface.d.ts",
    "example/webgpu.js", "example/webgpu.d.ts", "example/fonts.js", "subset-fonts.py",
    "example/delta.js", "example/input.js", "example/graphics.js", "example/view.js",
    "example/view.css", "example/pkg/terminal_engine_wasm.js",
    "example/pkg/terminal_engine_wasm.d.ts", "example/pkg/terminal_engine_wasm_bg.wasm",
    "example/pkg/LICENSE-MIT", "example/pkg/LICENSE-APACHE", "example/pkg/SHA256SUMS",
    "example/pkg/licenses/cargo-inventory.json", "example/pkg/licenses/native/NOTICE",
    "example/pkg-webgpu/terminal_engine_webgpu.js", "example/pkg-webgpu/terminal_engine_webgpu.d.ts",
    "example/pkg-webgpu/terminal_engine_webgpu_bg.wasm",
    "example/pkg-webgpu/LICENSE-MIT", "example/pkg-webgpu/LICENSE-APACHE", "example/pkg-webgpu/SHA256SUMS",
    "example/pkg-webgpu/licenses/cargo-inventory.json", "example/pkg-webgpu/licenses/native/NOTICE",
}
# Each generated WASM module carries its own notices and checksums.
MODULES = {"example/pkg/": (), "example/pkg-webgpu/": ("--features", "webgpu")}
WASM_FILES = {
    variant: tuple(stem + suffix for suffix in (".js", ".d.ts", "_bg.wasm", "_bg.wasm.d.ts"))
    for variant, stem in (("base", "terminal_engine_wasm"), ("webgpu", "terminal_engine_webgpu"))
}
MODULE_PATHS = {"base": "example/pkg/", "webgpu": "example/pkg-webgpu/"}
HOST_BINARIES = ("terminal-engine-browser-host", "terminal-engine-browser-iroh")


def sdk_name(package):
    return f"{package['name'].lstrip('@').replace('/', '-')}-{package['version']}.tgz"


def validate(version=None):
    package = json.loads((BROWSER / "package.json").read_text())
    if (package["name"] != "@reyamira/terminal-engine" or package.get("private", False)
            or package.get("publishConfig", {}).get("access") != "public"
            or package.get("license") != "MIT OR Apache-2.0" or package.get("type") != "module"):
        raise ValueError("Browser SDK must be a public, dual-licensed npm ES module")
    # Preview builds stay distinct until release preparation assigns a stable or RC version.
    number = r"(?:0|[1-9][0-9]*)"
    if not re.fullmatch(rf"{number}\.{number}\.{number}(?:-(?:preview\.{number}|rc\.[1-9][0-9]*))?",
                        package["version"]):
        raise ValueError("Browser SDK has an invalid stable, RC or preview version")
    if version is not None:
        from release_versions import parse_version
        parse_version(version)
        if package["version"] != version:
            raise ValueError(f"Browser SDK must match release {version}; run release.py prepare")
        for path in (BROWSER / "Cargo.toml", BROWSER / "host/Cargo.toml"):
            manifest = tomllib.loads(path.read_text())
            if manifest["package"]["version"] != version:
                raise ValueError(f"{path.relative_to(ROOT)}: expected release version {version}; run release.py prepare")
            for table in (manifest, *manifest.get("target", {}).values()):
                for section in ("dependencies", "dev-dependencies", "build-dependencies"):
                    for name, dependency in table.get(section, {}).items():
                        if isinstance(dependency, dict) and "path" in dependency:
                            sibling = tomllib.loads((path.parent / dependency["path"] / "Cargo.toml").read_text())
                            if (dependency.get("version") != "=" + version
                                    or sibling["package"]["version"] != version):
                                raise ValueError(f"{path.relative_to(ROOT)}: {name} must pin a release sibling to ={version}")
            local = [entry for entry in tomllib.loads(path.with_name("Cargo.lock").read_text())["package"]
                     if "source" not in entry]
            if any(entry["version"] != version for entry in local):
                raise ValueError(f"{path.with_name('Cargo.lock').relative_to(ROOT)}: stale local release versions")
    targets = [target for entry in package["exports"].values()
               for target in (entry.values() if isinstance(entry, dict) else (entry,))]
    for target in targets:
        if not target.startswith("./") or target[2:] not in REQUIRED:
            raise ValueError(f"Browser SDK export is not a packaged entry point: {target}")
    return package


def notices(destination, manifests):
    """Preserve Cargo license texts, native notices and MPL corresponding sources."""
    destination.mkdir(parents=True, exist_ok=True)
    for name in ("LICENSE-MIT", "LICENSE-APACHE"):
        shutil.copyfile(ROOT / name, destination / name)
    licenses = destination / "licenses"
    if licenses.exists():
        shutil.rmtree(licenses)
    shutil.copytree(ROOT / "crates/native/libghostty-vt-sys/licenses", licenses / "native")
    shutil.copytree(ROOT / "resources/ghostty/licenses", licenses / "resources")
    for path in (ROOT / "resources/ghostty").glob("NOTICE*.txt"):
        shutil.copyfile(path, licenses / path.name)
    packages = {}
    for manifest, platform, *features in manifests:
        # Without a selection, cover every feature that the manifest offers.
        selected = features[0] if features else ("--all-features",)
        metadata = json.loads(subprocess.check_output(
            ["cargo", "metadata", "--locked", "--offline", *selected, "--format-version=1",
             "--filter-platform", platform, "--manifest-path", str(manifest)], cwd=ROOT, text=True))
        for package in metadata["packages"]:
            packages[package["id"]] = package
    inventory = []
    source_notices = []
    for package in sorted(packages.values(), key=lambda item: item["id"]):
        source = Path(package["manifest_path"]).parent
        row = {key: package.get(key) for key in ("name", "version", "source", "license", "repository")}
        if package.get("source"):
            target = licenses / "cargo" / f"{package['name']}-{package['version']}"
            paths = {path for path in source.rglob("*") if path.is_file()
                     and path.name.lower().startswith(("license", "copying", "copyright", "notice"))}
            if package.get("license_file"):
                paths.add(source / package["license_file"])
            # Some dual-licensed crates ship only the SPDX declaration.
            # Distribute these under the Apache option with its full text.
            if not paths and package["name"] == "harfrust":
                # The crate omits its MIT notice. This copy comes from its release commit.
                target.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(BROWSER / "licenses/HARFRUST-MIT", target / "LICENSE-MIT")
                row["notices"] = ["LICENSE-MIT"]
                inventory.append(row)
                continue
            if not paths and package.get("license") in ("MIT OR Apache-2.0", "Apache-2.0"):
                target.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(ROOT / "LICENSE-APACHE", target / "LICENSE-APACHE")
                row["selected_license"] = "Apache-2.0"
                row["notices"] = ["LICENSE-APACHE"]
                inventory.append(row)
                continue
            if not paths:
                raise ValueError(f"No license text found for {package['id']}; collect its notices before packaging")
            for path in sorted(paths):
                relative = path.relative_to(source)
                output = target / relative
                output.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(path, output)
            row["notices"] = [str(path.relative_to(source)) for path in sorted(paths)]
            if "MPL" in (package.get("license") or ""):
                output = licenses / "sources" / target.name
                shutil.copytree(source, output, ignore=shutil.ignore_patterns(".git", "target"))
                source_notices.append(f"{target.name}: corresponding Source Code Form is included in sources/{target.name}/ under its original license.\n")
        inventory.append(row)
    (licenses / "cargo-inventory.json").write_text(json.dumps(inventory, indent=2) + "\n")
    (licenses / "SOURCE-AVAILABILITY.txt").write_text(
        "Cargo MPL corresponding sources, when present, are included below.\n" + "".join(source_notices)
        + "Native pinned source locations and terms are recorded in native/NOTICE.\n"
        + "System libraries, compiler runtimes and fonts are not included. Review their separate redistribution terms.\n")


def validate_archive(path, version=None):
    package = validate(version)
    with tarfile.open(path, "r:gz") as archive:
        members = archive.getmembers()
        files = {}
        for member in members:
            name = PurePosixPath(member.name)
            if (name.is_absolute() or ".." in name.parts or not name.parts or name.parts[0] != "package"
                    or not (member.isfile() or member.isdir())):
                raise ValueError(f"Unsafe npm archive member: {member.name}")
            if member.isfile():
                relative = name.relative_to("package").as_posix()
                if relative in files:
                    raise ValueError(f"Duplicate npm archive member: {relative}")
                files[relative] = member
        missing = REQUIRED - files.keys()
        if missing:
            raise ValueError(f"Browser npm archive is incomplete: {sorted(missing)}")
        packed = json.load(archive.extractfile(files["package.json"]))
        if packed != package:
            raise ValueError("Packed browser metadata differs from package.json")
        for name in files:
            generated = any(name.startswith(module + "licenses/") or (name.startswith(module) and name.endswith(".d.ts"))
                            for module in MODULES)
            if name not in REQUIRED and not generated and name not in (
                        "README", "README.md", "LICENSE", "LICENSE.md"):
                raise ValueError(f"Unexpected browser npm payload: {name}")
        for module in MODULES:
            sums = archive.extractfile(files[module + "SHA256SUMS"]).read().decode()
            covered = set()
            for line in sums.splitlines():
                digest, name = line.split("  ", 1)
                key = module + name
                if key not in files or key in covered:
                    raise ValueError(f"Invalid SDK checksum entry: {name}")
                with archive.extractfile(files[key]) as stream:
                    if hashlib.file_digest(stream, "sha256").hexdigest() != digest:
                        raise ValueError(f"SDK checksum mismatch: {name}")
                covered.add(key)
            if covered != {name for name in files if name.startswith(module)} - {module + "SHA256SUMS"}:
                raise ValueError("SDK checksums do not cover every generated file and notice")
    return package
