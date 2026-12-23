"""Input boundaries for the opt-in browser product graph.

Generated bindings come only from product dependencies, never the checkout.
External settings contain digests, not private paths or configuration contents.
"""

import hashlib
import json
from pathlib import Path
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parents[1]
PRODUCTS = ("wasm_base", "wasm_webgpu", "sdk", "host_binaries", "host")
COMPILE = ("wasm_base", "wasm_webgpu", "host_binaries")
WASM_TARGET = "wasm32-unknown-unknown"
HOST_TARGET = "x86_64-unknown-linux-gnu"
_PYTHON = ("python3", "-I", "-c",
           "import sys, zlib; print(sys.version, 'zlib', zlib.ZLIB_RUNTIME_VERSION)")
_PRODUCER = ("scripts/browser_stages.py", "scripts/browser_package.py", "scripts/package_files.py",
             "scripts/artifact_privacy.py", "scripts/artifact_sensitive.py")
_NOTICES = ("LICENSE-MIT", "LICENSE-APACHE", "crates/native/libghostty-vt-sys/licenses",
            "resources/ghostty/licenses", "resources/ghostty/NOTICE.txt",
            "resources/ghostty/NOTICE-dependencies.txt", "crates/wasm/licenses/HARFRUST-MIT")
_NATIVE_SYS = ("crates/native/libghostty-vt-sys/Cargo.toml", "crates/native/libghostty-vt-sys/build.rs",
               "crates/native/libghostty-vt-sys/src", "crates/native/libghostty-vt-sys/native")
_NATIVE_VT = ("crates/native/libghostty-vt/Cargo.toml", "crates/native/libghostty-vt/build.rs",
              "crates/native/libghostty-vt/src")
_ENGINE = ("Cargo.toml", "build.rs", "README.md", "src/lib.rs", "src/error.rs",
           *(path for name in ("intelligence", "interaction", "model", "observability", "runtime", "terminal", "transport")
             for path in (f"src/{name}.rs", f"src/{name}")))
_WASM_COMMON = ("browser_key.rs", "lib.rs", "live.rs", "packed.rs", "state.rs")
_WASM_VARIANTS = {"wasm_base": ("images.rs", "input.rs", "recording.rs", "replay.rs", "terminal.rs"),
                  "wasm_webgpu": ("gpu.rs", "session.rs")}
# The host embeds base bindings and these assets, never the WebGPU module.
HOST_ASSETS = ("live.html", "index.html", "live.js", "view.js", "input.js", "graphics.js",
               "connection.js", "client.js", "delta.js", "replay.js", "live.css", "view.css")


def _manifests(root, entry):
    """Cargo parses optional path dependencies even when they are not built."""
    pending, found = [entry], set()
    while pending:
        name = pending.pop()
        if name in found:
            continue
        found.add(name)
        manifest = root / name
        data = tomllib.loads(manifest.read_text())
        for replacements in (data.get("replace", {}), *data.get("patch", {}).values()):
            if any(isinstance(value, dict) and "path" in value for value in replacements.values()):
                raise ValueError("Optional browser reuse does not support Cargo path patches or replacements")
        for table in (data, *data.get("target", {}).values()):
            for section in ("dependencies", "dev-dependencies", "build-dependencies"):
                for dependency in table.get(section, {}).values():
                    if isinstance(dependency, dict) and "path" in dependency:
                        path = (manifest.parent / dependency["path"] / "Cargo.toml").resolve()
                        pending.append(path.relative_to(root).as_posix())
    return found


def placeholders(root):
    """Unused Cargo targets must exist, but their contents are not build inputs."""
    root = Path(root).resolve()
    manifests = _manifests(root, "crates/wasm/Cargo.toml") | _manifests(root, "crates/wasm/host/Cargo.toml")
    paths = set()
    for name in manifests:
        manifest = root / name
        data = tomllib.loads(manifest.read_text())
        directory = manifest.parent
        for default in ("src/lib.rs", "src/main.rs", "build.rs"):
            if (directory / default).is_file():
                paths.add((directory / default).relative_to(root).as_posix())
        explicit = [data["lib"]] if "lib" in data else []
        for kind in ("bin", "example", "test", "bench"):
            for target in data.get(kind, ()):
                if "path" in target:
                    explicit.append(target)
        build = data.get("package", {}).get("build")
        if isinstance(build, str):
            explicit.append({"path": build})
        for target in explicit:
            if "path" in target:
                paths.add((directory / target["path"]).relative_to(root).as_posix())
        prefix = directory.relative_to(root)
        listing = subprocess.check_output(
            ["git", "ls-files", "-z", "--cached", "--",
             *(str(prefix / target) for target in ("examples", "tests", "benches", "src/bin"))], cwd=root)
        for file in listing.decode().split("\0"):
            if file.endswith(".rs"):
                relative = (root / file).relative_to(directory)
                depth = 3 if relative.parts[:2] == ("src", "bin") else 2
                if len(relative.parts) == depth or (len(relative.parts) == depth + 1 and relative.name == "main.rs"):
                    paths.add(file)
    return tuple(sorted(_tracked(root, paths)))


def _product(product):
    if product not in PRODUCTS:
        raise ValueError(f"Unknown browser product: {product}")


def _tracked(root, paths):
    """Expand indexed directories without ignored output or private local files."""
    files = set()
    for name in paths:
        path = root / name
        if path.is_dir():
            result = subprocess.check_output(["git", "ls-files", "-z", "--cached", "--", name], cwd=root)
            selected = set(result.decode().rstrip("\0").split("\0")) if result else set()
            if not selected:
                raise ValueError(f"No tracked browser inputs in {name}")
            unknown = subprocess.check_output(
                ["git", "ls-files", "-z", "--others", "--exclude-standard", "--", name], cwd=root)
            if unknown:
                raise ValueError(f"Untracked browser input below {name}; add it to the source index first")
            files.update(selected)
        else:
            # Exact declarations permit reviewed producer changes before commit.
            files.add(name)
    for name in files:
        path = root / name
        if not path.is_file() or path.resolve() != path.absolute():
            raise ValueError(f"Browser input must be a regular, symlink-free file: {name}")
    return files


def _package_files(root):
    package = json.loads((root / "crates/wasm/package.json").read_text())
    paths = ["crates/wasm/package.json"]
    for name in package["files"]:
        path = Path(name)
        if path.is_absolute() or ".." in path.parts:
            raise ValueError(f"Browser package input escapes its package: {name}")
        if path.parts[:2] in (("example", "pkg"), ("example", "pkg-webgpu")):
            continue
        if any(character in name for character in "*?["):
            raise ValueError(f"Non-generated browser package inputs must name exact files: {name}")
        paths.append("crates/wasm/" + name)
    # npm includes these regardless of files[]. They are optional here.
    tracked = set(subprocess.check_output(
        ["git", "ls-files", "-z", "--cached", "--", "crates/wasm"], cwd=root).decode().split("\0"))
    for entry in (root / "crates/wasm").iterdir():
        if entry.is_file() and entry.name.lower().startswith(("readme", "license", "copying")):
            name = "crates/wasm/" + entry.name
            if name not in tracked:
                raise ValueError("An untracked browser package auto-include file could expose private data")
            paths.append(name)
    return paths


def source_files(root, product):
    """Return exact repository-relative producer inputs, sorted for staging."""
    _product(product)
    root = Path(root).resolve()
    paths = list(_PRODUCER)
    if product in _WASM_VARIANTS:
        paths += ["crates/wasm/Cargo.toml", "crates/wasm/Cargo.lock", "crates/wasm/build.sh",
                  *("crates/wasm/src/" + name for name in (*_WASM_COMMON, *_WASM_VARIANTS[product])),
                  *_NATIVE_SYS, "scripts/native-build-env.sh"]
        if product == "wasm_webgpu":
            paths += [*_ENGINE, *_NATIVE_VT, "src/graphics.rs", "src/graphics",
                      "crates/vendor/glyphon/Cargo.toml", "crates/vendor/glyphon/src"]
    elif product == "host_binaries":
        paths += ["crates/wasm/host/Cargo.toml", "crates/wasm/host/Cargo.lock", "crates/wasm/host/src",
                  "crates/wasm/src/browser_key.rs", *_ENGINE, *_NATIVE_SYS, *_NATIVE_VT,
                  "scripts/native-build-env.sh", "crates/remote/Cargo.toml", "crates/remote/src",
                  *(path for name in ("automation", "document", "persistence")
                    for path in (f"src/{name}.rs", f"src/{name}")),
                  "src/observation.rs", "src/observation/recording.rs", "src/observation/recording",
                  "resources/ghostty/NOTICE.txt", "resources/ghostty/licenses/GHOSTTY-MIT.txt",
                  "resources/ghostty/terminfo/ghostty.terminfo",
                  "resources/ghostty/shell-integration/fish/vendor_conf.d/ghostty-shell-integration.fish",
                  "resources/terminal-engine", *("crates/wasm/example/" + name for name in HOST_ASSETS)]
    else:
        paths += [*_NOTICES, "crates/wasm/Cargo.lock", "scripts/release_versions.py"]
        if product == "sdk":
            paths += _package_files(root)
        else:
            paths += ["crates/wasm/package.json", "crates/wasm/host/Cargo.toml", "crates/wasm/host/Cargo.lock",
                      "crates/remote/Cargo.toml"]
    entries = ("crates/wasm/host/Cargo.toml",) if product == "host_binaries" else ("crates/wasm/Cargo.toml",)
    if product == "host":
        entries += ("crates/wasm/host/Cargo.toml",)
    for entry in entries:
        paths.extend(_manifests(root, entry))
    # Cargo configuration inside the copied tree is a tracked input. Parent and
    # Cargo-home configuration outside it is separately digested in settings().
    for manifest in tuple(name for name in paths if name.endswith("Cargo.toml")):
        directory = Path(manifest).parent
        for parent in (directory, *directory.parents):
            for name in (".cargo/config.toml", ".cargo/config", "rust-toolchain.toml", "rust-toolchain"):
                candidate = parent / name
                if (root / candidate).is_file():
                    paths.append(candidate.as_posix())
    return tuple(sorted(_tracked(root, paths)))


def tools(product, baseline="2.28"):
    """Commands whose executable bytes and output Gihon binds into the key."""
    _product(product)
    commands = {"python": _PYTHON}
    if product in COMPILE:
        commands.update({"bash": ("bash", "--version"), "cargo": ("cargo", "--version"),
                         "rustc": ("rustc", "-vV"), "zig": ("zig", "version"), "tar": ("tar", "--version")})
    if product in _WASM_VARIANTS:
        commands["wasm_bindgen"] = ("wasm-bindgen", "--version")
    if product in ("sdk", "host"):
        commands["cargo"] = ("cargo", "--version")
    if product == "sdk":
        commands.update({"node": ("node", "-p", "JSON.stringify(process.versions)"), "npm": ("npm", "--version")})
    if product == "host_binaries":
        commands["tic"] = ("tic", "-V")
        if baseline:
            commands["cargo_zigbuild"] = ("cargo-zigbuild", "--version")
        else:
            commands.update({"cc": ("cc", "-v"), "ld": ("ld", "--version"), "libc": ("ldd", "--version")})
    if product == "host":
        commands.update({"rustc": ("rustc", "-vV"), "gzip": ("gzip", "--version"),
                         "readelf": ("readelf", "--version"), "tar": ("tar", "--version")})
    return commands


def environment(product):
    _product(product)
    variables = ["SOURCE_DATE_EPOCH"]
    if product in ("host_binaries", "host"):
        variables.append("TERMINAL_ENGINE_GLIBC")
    return tuple(variables)


def _digest(files):
    digest = hashlib.sha256()
    for name, path in sorted(files):
        digest.update(name.encode() + b"\0")
        with path.open("rb") as stream:
            digest.update(hashlib.file_digest(stream, "sha256").digest())
        digest.update(b"1" if path.stat().st_mode & 0o111 else b"0")
    return digest.hexdigest()


def _tree(path):
    if not path.is_dir():
        raise ValueError("Ghostty dependency inputs must name an existing directory")
    files = []
    for entry in path.rglob("*"):
        if entry.is_symlink():
            raise ValueError("Ghostty dependency inputs must not contain symbolic links")
        if entry.is_file():
            files.append((entry.relative_to(path).as_posix(), entry))
    return _digest(files)


def _validate_cargo_configuration(path):
    config = tomllib.loads(path.read_text())
    if config.get("paths"):
        raise ValueError("Optional browser reuse does not support Cargo path overrides")
    for source in config.get("source", {}).values():
        if any(key in source for key in ("directory", "local-registry", "replace-with")):
            raise ValueError("Optional browser reuse does not support Cargo source replacements")
        if any(str(source.get(key, "")).startswith("file:") for key in ("registry", "git")):
            raise ValueError("Optional browser reuse does not support local Cargo sources")
    for registry in config.get("registries", {}).values():
        if str(registry.get("index", "")).startswith(("file:", "sparse+file:")):
            raise ValueError("Optional browser reuse does not support local Cargo registries")
    for replacements in config.get("patch", {}).values():
        if any(isinstance(value, dict) and "path" in value for value in replacements.values()):
            raise ValueError("Optional browser reuse does not support Cargo path patches")


def _cargo_configuration(env, tree):
    files = []
    cargo_home = Path(env.get("CARGO_HOME", str(Path(env["HOME"]) / ".cargo")))
    for name in ("config", "config.toml"):
        if (cargo_home / name).is_file():
            _validate_cargo_configuration(cargo_home / name)
            files.append(("cargo_home/" + name, cargo_home / name))
    for level, parent in enumerate(Path(tree).resolve().parents):
        for name in ("config", "config.toml"):
            path = parent / ".cargo" / name
            if path.is_file():
                _validate_cargo_configuration(path)
                files.append((f"ancestor_{level}/" + name, path))
    for name in ("config", "config.toml"):
        path = Path(tree) / ".cargo" / name
        if path.is_file():
            _validate_cargo_configuration(path)
    return _digest(files)


def _notice_inputs(product, env, tree):
    # Match the feature/platform selections used by browser_stages.notices().
    selections = [("crates/wasm/Cargo.toml", WASM_TARGET, ())]
    if product == "sdk":
        selections.append(("crates/wasm/Cargo.toml", WASM_TARGET, ("--features", "webgpu")))
    else:
        selections.append(("crates/wasm/host/Cargo.toml", HOST_TARGET, ("--all-features",)))
    packages = {}
    for manifest, platform, features in selections:
        output = subprocess.check_output(
            ["cargo", "metadata", "--locked", "--offline", *features, "--format-version=1",
             "--filter-platform", platform, "--manifest-path", str(tree / manifest)],
            cwd=tree, env=env, stderr=subprocess.PIPE)
        for package in json.loads(output)["packages"]:
            if not package.get("source") and not Path(package["manifest_path"]).resolve().is_relative_to(tree.resolve()):
                raise ValueError("Browser Cargo metadata contains a local package outside the declared source tree")
            if package.get("source"):
                packages[package["id"]] = package
    files = []
    for package in packages.values():
        source = Path(package["manifest_path"]).parent
        selected = {path for path in source.rglob("*") if path.is_file()
                    and path.name.lower().startswith(("license", "copying", "copyright", "notice"))}
        # The inventory also reads license/repository metadata from this file.
        selected.add(source / "Cargo.toml")
        if package.get("license_file"):
            selected.add(source / package["license_file"])
        if "MPL" in (package.get("license") or ""):
            selected.update(path for path in source.rglob("*") if path.is_file()
                            and not {".git", "target"}.intersection(path.relative_to(source).parts))
        files.extend((package["id"] + "/" + path.relative_to(source).as_posix(), path) for path in selected)
    return _digest(files)


def settings(product, environment, tree, cache=None):
    """Fixed producer policy and digest-only identities of external inputs."""
    _product(product)
    tree = Path(tree)
    # Share this cache only within one complete fingerprint round. The graph
    # must start with a fresh dictionary for its post-build comparison.
    cache = {} if cache is None else cache
    values = {"locale": "C"}
    if product in COMPILE:
        values.update({"cargo_locked": "true", "cargo_offline": "true", "profile": "release",
                       "incremental": "0", "native_cpu": "baseline", "native_optimize": "ReleaseFast"})
        dependencies = environment.get("GHOSTTY_ZIG_SYSTEM_DIR")
        if dependencies:
            key = ("ghostty_dependencies", dependencies)
            if key not in cache:
                cache[key] = _tree(Path(dependencies))
            values["ghostty_dependencies"] = cache[key]
        else:
            values["ghostty_dependencies"] = "pinned_zig_downloads"
    if product in _WASM_VARIANTS:
        values.update({"features": "webgpu" if product == "wasm_webgpu" else "",
                       "bindgen_target": "web", "bindgen_remove_name_section": "true"})
    elif product == "sdk":
        values["npm_ignore_scripts"] = "true"
    elif product == "host_binaries":
        values["features"] = "bundled-assets,iroh"
    key = ("cargo_configuration", str(tree))
    if key not in cache:
        cache[key] = _cargo_configuration(environment, tree)
    values["cargo_configuration"] = cache[key]
    if product in ("sdk", "host"):
        values["cargo_notices"] = _notice_inputs(product, environment, tree)
    return values
