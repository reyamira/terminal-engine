"""Input boundaries for the browser product graph.

Generated bindings come only from product dependencies, never the checkout.
External settings contain digests, not private paths or configuration contents.
"""

import json
import os
import sys
from pathlib import Path
import shutil
import subprocess
import build_identity

from cargo_inputs import configuration_digest, digest, manifests, settings_files, tree_digest
ROOT = Path(__file__).resolve().parents[1]

PRODUCTS = ("metadata", "wasm_base", "wasm_webgpu", "sdk", "host_binaries", "host", "archives")
COMPILE = ("wasm_base", "wasm_webgpu", "host_binaries")
WASM_TARGET = "wasm32-unknown-unknown"
HOST_TARGET = "x86_64-unknown-linux-gnu"
_PYTHON = ("python3", "-I", "-c",
           "import sys, zlib; print(sys.version, 'zlib', zlib.ZLIB_RUNTIME_VERSION)")
_PROBE = ("scripts/browser_inputs.py", *build_identity.SOURCES)
_PRODUCER = ("scripts/browser_stages.py", "scripts/browser_compile.py", "scripts/browser_package.py",
             "scripts/package_files.py", "scripts/artifact_privacy.py", "scripts/artifact_sensitive.py", *_PROBE)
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


def _package_files(root, files):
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
    # Stage only named source inputs, including npm's automatic top-level includes.
    for name in files:
        path = Path(name)
        if (path.parent.as_posix() == "crates/wasm"
                and path.name.lower().split(".", 1)[0] in ("readme", "license", "licence", "copying")):
            paths.append(name)
    return paths


def source_files(root, product, files):
    """Return exact repository-relative producer inputs, sorted for staging."""
    _product(product)
    root = Path(root).resolve()
    paths = list(("scripts/browser_compile.py", *_PROBE) if product in COMPILE else _PRODUCER)
    if product in ("metadata", "archives"):
        paths += ["crates/wasm/package.json", "crates/wasm/Cargo.toml", "crates/wasm/Cargo.lock",
                  "crates/wasm/host/Cargo.toml", "crates/wasm/host/Cargo.lock", "scripts/release_versions.py"]
    elif product in _WASM_VARIANTS:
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
            paths += _package_files(root, files)
            paths += ["scripts/browser_release_checks.py",
                      *("crates/wasm/checks/" + name for name in
                        ("replay.mjs", "input.mjs", "local.mjs", "delta.mjs", "packed.mjs"))]
        else:
            paths += ["crates/wasm/package.json", "crates/wasm/host/Cargo.toml", "crates/wasm/host/Cargo.lock",
                      "crates/remote/Cargo.toml"]
            if product == "host":
                paths += ["scripts/browser_release_checks.py"]
    entries = ("crates/wasm/host/Cargo.toml",) if product == "host_binaries" else ("crates/wasm/Cargo.toml",)
    if product in ("host", "metadata", "archives"):
        entries += ("crates/wasm/host/Cargo.toml",)
    paths.extend(manifests(root, *entries))
    # Checkout configuration is a source input. External configuration is separately digested.
    paths.extend(settings_files(root, (name for name in paths if name.endswith("Cargo.toml"))))
    names = set(paths)
    prefixes = tuple(name.rstrip("/") + "/" for name in paths)
    return tuple(sorted(name for name in files if name in names or name.startswith(prefixes)))


def tools(product, baseline="2.28"):
    """Commands whose executable bytes and output Gihon binds into the key."""
    _product(product)
    commands = {"python": _PYTHON, "bash": ("bash", "--version")}
    if product in COMPILE:
        commands.update({"bash": ("bash", "--version"), "cargo": ("cargo", "--version"),
                         "rustc": ("rustc", "-vV"), "zig": ("zig", "version"), "tar": ("tar", "--version")})
    if product in _WASM_VARIANTS:
        commands["wasm_bindgen"] = ("wasm-bindgen", "--version")
    if product in ("sdk", "host"):
        commands["cargo"] = ("cargo", "--version")
    if product == "sdk":
        commands.update({"node": ("node", "-p", "JSON.stringify(process.versions)"), "npm": ("npm", "--version")})
    if product == "host":
        commands["shell"] = ("/bin/sh", "-c", "printf '%s\\n' browser-host-protocol")
        commands["stty"] = ("stty", "--version")
        commands["libc"] = ("ldd", "--version")
    if product == "host_binaries":
        commands["tic"] = ("tic", "-V")
        if baseline:
            commands["cargo_zigbuild"] = ("cargo-zigbuild", "--version")
        else:
            commands.update({"cc": ("cc", "-v"), "ld": ("ld", "--version"), "libc": ("ldd", "--version")})
    if product != "metadata":
        commands["external_inputs"] = ("python3", "-B", "scripts/browser_inputs.py", "--probe", product)
    if product in ("host", "archives"):
        commands.update({"rustc": ("rustc", "-vV"), "gzip": ("gzip", "--version"),
                         "readelf": ("readelf", "--version"), "tar": ("tar", "--version")})
    return commands


def environment(product):
    _product(product)
    variables = ["SOURCE_DATE_EPOCH"]
    if product in ("host_binaries", "host", "archives"):
        variables.append("TERMINAL_ENGINE_GLIBC")
    if product == "archives":
        variables.extend(("GITHUB_ACTIONS", "GITHUB_SHA"))
    return tuple(variables)


def probe_output(command, **options):
    """Keep successful diagnostics out of tool identities, but retain all failure output."""
    result = subprocess.run(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, text=True, **options)
    if result.returncode:
        sys.stderr.write(result.stdout)
        sys.stderr.write(result.stderr)
        result.check_returncode()
    return result.stdout


def _notice_inputs(product, env, root):
    # Match the feature/platform selections used by browser_stages.notices().
    selections = [("crates/wasm/Cargo.toml", WASM_TARGET, ())]
    if product == "sdk":
        selections.append(("crates/wasm/Cargo.toml", WASM_TARGET, ("--features", "webgpu")))
    else:
        selections.append(("crates/wasm/host/Cargo.toml", HOST_TARGET, ("--all-features",)))
    packages = {}
    for manifest, platform, features in selections:
        output = probe_output(
            ["cargo", "metadata", "--locked", "--offline", *features, "--format-version=1",
             "--filter-platform", platform, "--manifest-path", str(root / manifest)],
            cwd=root, env=env)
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
        target = WASM_TARGET if product in _WASM_VARIANTS else HOST_TARGET
        parts = ("rust", f"std={target}", "zig")
        if parts not in cache:
            cache[parts] = json.loads(probe_output(
                build_identity.probe(*parts), cwd=root, env=environment))
        values["toolchain"] = cache[parts]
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
    if product in (*COMPILE, "sdk", "host"):
        if "cargo_configuration" not in cache:
            cache["cargo_configuration"] = configuration_digest(environment, root, Path(trees))
        values["cargo_configuration"] = cache["cargo_configuration"]
    if product in ("sdk", "host"):
        values["cargo_notices"] = _notice_inputs(product, environment, root)
    if product in ("host", "archives"):
        values["source_dirty"] = source_dirty(root)
    return values


def producer_environment(environment):
    """Use the same explicit compiler environment in probes and isolated producers."""
    inherited = ("PATH", "HOME", "TMPDIR", "CARGO_HOME", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN",
                 "CARGO_BUILD_JOBS", "CARGO_TARGET_DIR", "SOURCE_DATE_EPOCH", "ZIG",
                 "ZIG_GLOBAL_CACHE_DIR", "GHOSTTY_SOURCE_ARCHIVE", "GHOSTTY_ZIG_SYSTEM_DIR",
                 "TERMINAL_ENGINE_GLIBC", "TE_GIHON_TREES", "TE_COMMAND_ID", "GITHUB_ACTIONS", "GITHUB_SHA")
    checkout = Path(environment.get("TE_NATIVE_CHECKOUT", ROOT))
    selected = {name: environment[name] for name in inherited if environment.get(name)}
    selected["PATH"] = os.pathsep.join(str(checkout / entry) for entry in environment["PATH"].split(os.pathsep))
    if "/" in selected.get("ZIG", ""):
        selected["ZIG"] = str((checkout / selected["ZIG"]).resolve())
    sources = checkout / "target/sources"
    for name, default in (("ZIG_GLOBAL_CACHE_DIR", checkout / "target/zig-global-cache"),
                          ("GHOSTTY_SOURCE_ARCHIVE", sources / "ghostty.tar.gz"),
                          ("GHOSTTY_ZIG_SYSTEM_DIR", sources / "deps")):
        if name not in selected and (name == "ZIG_GLOBAL_CACHE_DIR" or default.exists()):
            selected[name] = str(default)
    for name in ("CARGO_TARGET_DIR", "CARGO_HOME", "RUSTUP_HOME", "TMPDIR", "ZIG_GLOBAL_CACHE_DIR",
                 "GHOSTTY_SOURCE_ARCHIVE", "GHOSTTY_ZIG_SYSTEM_DIR"):
        if name in selected:
            selected[name] = str((checkout / selected[name]).resolve())
    return {**selected, "CARGO_NET_OFFLINE": "true", "CARGO_INCREMENTAL": "0", "LC_ALL": "C",
            "PYTHONDONTWRITEBYTECODE": "1",
            "WASM_BINDGEN": shutil.which("wasm-bindgen", path=selected["PATH"]) or "wasm-bindgen"}


def source_dirty(root=None):
    checkout = Path(os.environ.get("TE_NATIVE_CHECKOUT", root or ROOT))
    return bool(probe_output(["git", "status", "--porcelain", "--untracked-files=all"],
                             cwd=checkout).strip())


def probe(product):
    """Read external inputs only on the host that executes this product."""
    environment = producer_environment(os.environ)
    trees = Path(os.environ.get("TE_GIHON_TREES", ROOT / "target/gihon-ci/store/trees"))
    print(json.dumps(settings(product, environment, ROOT, trees), sort_keys=True))


def prepare(scopes):
    """Download locked Cargo inputs explicitly, never from an identity probe."""
    if not scopes or set(scopes) - {"wasm", "host"}:
        raise ValueError("Select browser preparation scopes: wasm,host, wasm or host")
    environment = {**producer_environment(os.environ), "CARGO_NET_OFFLINE": "false"}
    for scope in dict.fromkeys(scopes):
        manifest = "crates/wasm/" + ("host/" if scope == "host" else "") + "Cargo.toml"
        target = HOST_TARGET if scope == "host" else WASM_TARGET
        subprocess.run(["cargo", "fetch", "--locked", "--target", target, "--manifest-path",
                        str(ROOT / manifest)], cwd=ROOT, env=environment, check=True)

if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--prepare":
        prepare(sys.argv[2].split(","))
        raise SystemExit(0)
    if sys.argv[1:] == ["--dirty"]:
        print(json.dumps(source_dirty()))
        raise SystemExit(0)
    if len(sys.argv) != 3 or sys.argv[1] != "--probe":
        raise SystemExit("Usage: browser_inputs.py --probe PRODUCT")
    probe(sys.argv[2])
