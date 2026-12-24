"""Input boundaries for the browser product graph.

Generated bindings come only from product dependencies, never the checkout.
External settings contain digests, not private paths or configuration contents.
"""

import json
from pathlib import Path
import subprocess

from cargo_inputs import configuration_digest, digest, manifests, settings_files, tracked, tree_digest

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


def _product(product):
    if product not in PRODUCTS:
        raise ValueError(f"Unknown browser product: {product}")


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
    paths.extend(manifests(root, *entries))
    # Checkout configuration is a source input. External configuration is separately digested.
    paths.extend(settings_files(root, (name for name in paths if name.endswith("Cargo.toml"))))
    return tuple(sorted(tracked(root, paths)))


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


def _notice_inputs(product, env, root):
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
             "--filter-platform", platform, "--manifest-path", str(root / manifest)],
            cwd=root, env=env, stderr=subprocess.PIPE)
        for package in json.loads(output)["packages"]:
            if not package.get("source") and not Path(package["manifest_path"]).resolve().is_relative_to(root):
                raise ValueError("Browser Cargo metadata contains a local package outside the source checkout")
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
    return digest(files)


def settings(product, environment, root, trees, cache=None):
    """Fixed producer policy and digest-only identities of external inputs.

    ROOT is the checkout. TREES is the directory that holds the private input tree of each product.
    """
    _product(product)
    root = Path(root).resolve()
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
                cache[key] = tree_digest(Path(dependencies))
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
    if "cargo_configuration" not in cache:
        cache["cargo_configuration"] = configuration_digest(environment, root, Path(trees))
    values["cargo_configuration"] = cache["cargo_configuration"]
    if product in ("sdk", "host"):
        values["cargo_notices"] = _notice_inputs(product, environment, root)
    return values
