"""Declare the host checks and registry crates of a release as Gihon products.

release.py and local_release.py build these products. Gihon decides which ones still match, and schedules the others.
Each product declares only the files, tools, settings and baseline that can change its result.
An isolated check runs in a private tree of its declared files, so a missing declaration fails instead of passing.
Only `registry` depends on the commit. Every other result stays valid for a new commit with the same inputs.

The hosted graph in ci_graph.py takes the inputs and commands of the shared checks from linux_check. Its products stay
separate: they use a prebuilt VT, and the runner image identifies most of their tools. Here, checks build the pinned
native source and probe each tool. The store can also hold private baselines, so no job exports it.
"""

import os
from pathlib import Path
import platform
import shlex
import shutil
import subprocess
import sys

from cargo_inputs import configuration_digest, digest, empty_files, settings_files, tracked, tree_digest
from release_versions import ROOT, workspace
from source_inventory import EXCLUDED

PROJECT = "terminal-engine-release"
STATE = ROOT / "target/release-driver"
STORE = STATE / "store"
STAGES = ("fmt", "licenses", "api", "features", "registry")
# A hosted release also runs these Linux x86_64 jobs. Local releases run the same commands
# with the hosted compiler and profile.
LINUX_STAGES = ("contracts", "source", "vulkan")
LOCAL_STAGES = (*STAGES, *LINUX_STAGES)
LINUX_RUST = "1.96.0"
REGISTRY = ("registry_contents", "registry_consumer", "registry", "registry_preflight")

# Tracked inputs of the workspace. Cargo loads each member, also if a check does not compile it.
ENGINE = ("Cargo.toml", "Cargo.lock", "build.rs", "README.md", "src", "resources", "crates/native", "crates/vendor")
LIBRARIES = (*ENGINE, "crates/operations/src", "crates/remote/src")
NATIVE_SCRIPT = "scripts/native-build-env.sh"

# These settings change where or how fast a command works, not its result.
NEUTRAL = ("CARGO_BUILD_JOBS", "CARGO_HOME", "CARGO_NET_OFFLINE", "RUSTUP_HOME", "ZIG_GLOBAL_CACHE_DIR",
           # The content of these inputs has its own digests.
           "GHOSTTY_SOURCE_ARCHIVE", "GHOSTTY_ZIG_SYSTEM_DIR")
SETTINGS = ("CC", "CXX", "AR", "CFLAGS", "CXXFLAGS", "CPPFLAGS", "LDFLAGS", "LD_LIBRARY_PATH", "SOURCE_DATE_EPOCH",
            "TARGET", "TERMINAL_ENGINE_GLIBC", "TE_NATIVE_CFLAGS", "TE_PRIVATE_BUILD", "TIC")
SETTING_PREFIXES = ("CARGO_", "RUST", "ZIG", "PKG_CONFIG", "CC_", "CXX_", "AR_", "CFLAGS_", "CXXFLAGS_",
                    "LIBGHOSTTY_")


def environment(jobs=None):
    """Return the environment of every producer. JOBS is the CPU budget that two compiling checks share."""
    if "DOCS_RS" in os.environ:
        raise ValueError("Unset DOCS_RS; documentation builds do not verify native release inputs")
    if os.environ.get("GHOSTTY_SOURCE_DIR"):
        raise ValueError("Unset GHOSTTY_SOURCE_DIR; release checks require the pinned archive")
    native = ("GHOSTTY_SOURCE_ARCHIVE", "GHOSTTY_ZIG_SYSTEM_DIR")
    # Checks build the pinned native source, never a prebuilt VT. They get no credentials.
    # A Ghostty terminal also sets GHOSTTY_ variables for its own session.
    result = {name: value for name, value in os.environ.items()
              if not name.startswith("TE_CI_VT") and name != "CARGO_TARGET_DIR"
              and not (name.startswith("GHOSTTY_") and name not in native)
              and not any(secret in name for secret in ("TOKEN", "PASSWORD", "SECRET"))}
    sources = Path(os.environ.get("TE_NATIVE_SOURCE_DIR") or ROOT / "target/sources")
    for name, default in zip(native, (sources / "ghostty.tar.gz", sources / "deps")):
        path = Path(result.get(name) or default)
        if not path.exists():
            raise ValueError(f"Set {name} to the pinned native input; it does not exist: {path}")
        result[name] = str(path.resolve())
    zig = shutil.which(os.environ.get("ZIG") or "zig")
    if not zig:
        raise ValueError("Cannot find Zig")
    result["ZIG"] = str(Path(zig).absolute())
    result["ZIG_GLOBAL_CACHE_DIR"] = str(Path(result.get("ZIG_GLOBAL_CACHE_DIR")
                                              or ROOT / "target/zig-global-cache").absolute())
    result.setdefault("TMPDIR", "/tmp")
    if jobs:
        result["CARGO_BUILD_JOBS"] = str(max(1, jobs // 2))
    return result


def prepare():
    """Install the hosted compiler if it is missing, because tool probes cannot install it."""
    if subprocess.run(["rustup", "run", LINUX_RUST, "cargo", "--version"],
                      stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode:
        subprocess.run(["rustup", "toolchain", "install", LINUX_RUST, "--profile", "minimal", "--no-self-update"],
                       check=True)


def selection(linux):
    """Return the products of the publication checks, or of all checks of a local release."""
    return tuple(name for stage in (LOCAL_STAGES if linux else STAGES)
                 for name in (REGISTRY if stage == "registry" else (stage,)))


def published_names(manifests):
    return [data["package"]["name"] for data in manifests.values() if data["package"].get("publish") not in (False, [])]


def input_files(paths, files):
    """Expand PATHS. Without FILES, ask Git and refuse untracked files, because release evidence needs an exact source.

    The CI graph supplies its tracked FILES. It declares all products for each local command, so an unrelated new
    file must not stop it.
    """
    if files is None:
        return tuple(sorted(tracked(ROOT, paths)))
    found = set()
    for path in paths:
        selected = {name for name in files if name == path or name.startswith(path + "/")}
        if not selected:
            raise ValueError(f"No tracked producer inputs in {path}")
        found |= selected
    return tuple(sorted(found))


def workspace_files(*paths, files=None):
    """Return the tracked files below PATHS with every manifest and Cargo setting of the workspace."""
    manifests = [path.relative_to(ROOT).as_posix() for path in workspace()]
    return input_files({*paths, *manifests, *settings_files(ROOT, manifests)}, files)


def source_files(files=None):
    """Return every tracked file that a source archive can contain."""
    listed = files
    if listed is None:
        listed = subprocess.check_output(["git", "ls-files", "-z", "--cached"], cwd=ROOT).decode().split("\0")
    return input_files({name.partition("/")[0] for name in listed if name} - set(EXCLUDED), files)


def linux_check(name, files=None):
    """Return the tracked inputs and the command of a check that hosted CI also runs. Look up no tool or setting."""
    if name == "contracts":
        return (workspace_files(*LIBRARIES, "crates/remote", "crates/bindings/src", "tests/fixtures",
                                "scripts/check-behavior.sh", NATIVE_SCRIPT, files=files),
                ("bash", "scripts/check-behavior.sh", "all"))
    if name == "vulkan":
        # The public check-gpu-portability.sh starts a graph. This product runs its producer directly.
        return (workspace_files(*ENGINE, "examples/gpu_portability", "scripts/gpu-portability-producer.sh", files=files),
                ("bash", "scripts/gpu-portability-producer.sh", "build"))
    if name == "source":
        return source_files(files), ("bash", "scripts/check-source-consumer.sh")
    raise ValueError(f"Unknown Linux check: {name}")


def rust(toolchain=None):
    select = (f"+{toolchain}",) if toolchain else ()
    return {"cargo": ("cargo", *select, "--version"), "rustc": ("rustc", *select, "-Vv")}


def products(version, manifests, baseline):
    """Return the Gihon fields of each check and registry product."""
    env = environment()
    target = f"{platform.machine()}-{sys.platform}"
    selected = sorted(name for name in env if name not in NEUTRAL and not name.startswith("CARGO_TERM_")
                      and (name in SETTINGS or name.startswith(SETTING_PREFIXES)))
    cargo = {"cargo_configuration": configuration_digest(env, ROOT, STORE / "trees")}
    native = {"ghostty_archive": digest([("archive", Path(env["GHOSTTY_SOURCE_ARCHIVE"]))]),
              "ghostty_dependencies": tree_digest(env["GHOSTTY_ZIG_SYSTEM_DIR"])}
    shell = {"bash": ("bash", "--version"),
             "python": ("python3", "-I", "-c", "import sys; print(sys.version)")}
    compiler = {**shell, "cc": ("cc", "-v"), "ld": ("ld", "--version"), "libc": ("ldd", "--version"),
                "zig": (env["ZIG"], "version")}
    # Without tic, a build embeds no terminal description. A later installation changes this identity.
    tic = env.get("TIC") or "tic"
    if shutil.which(tic):
        compiler["tic"] = (tic, "-V")

    def product(files, command, tools, *, cache=None, isolated=True, compiles=False, **fields):
        # Each check has its own Cargo target directory, so checks that run together do not wait for a lock.
        prefix = [f"{name}={value}" for name, value in {
            "CARGO_TARGET_DIR": cache and ROOT / cache, **fields.pop("variables", {})}.items() if value]
        return {"generated": files, "command": ["env", *prefix, *command] if prefix else command,
                "tools": tools, "environment": selected, "settings": {**cargo, **(native if compiles else {})},
                "target": target,
                **({"isolated": True, "empty_files": empty_files(ROOT, files)} if isolated else {}), **fields}

    def check(name, *arguments, against="none", **fields):
        # Declared inputs already identify the rules of a check. Change the label for a rule outside them.
        return product(*arguments, verify={"policy": f"{name}-v1", "baseline": against}, **fields)

    def registry(command):
        return ["bash", "-c", f"exec python3 -B scripts/registry_packages.py {command}"]

    release_script = ("scripts/check-release.sh", "scripts/release_versions.py", NATIVE_SCRIPT)
    registry_script = ("scripts/registry_packages.py", "scripts/release_versions.py")
    crates = [f"{name}-{version}.crate" for name in published_names(manifests)]
    # Cargo lists package files with Git, so packaging uses the checkout.
    packaged = workspace_files(*ENGINE, "LICENSE-APACHE", "LICENSE-MIT", "examples", "tests", "crates/operations",
                               "crates/remote", *registry_script)
    packaging = {**rust(), **shell, "git": ("git", "--version")}
    hosted = {"RUSTUP_TOOLCHAIN": LINUX_RUST}
    return {
        # Cheap failures come first.
        "fmt": check("fmt", workspace_files("Cargo.lock", "build.rs", "src", "examples", "tests", "crates/native",
                                            "crates/vendor", "crates/operations", "crates/remote",
                                            "crates/bindings/src", "crates/bindings/examples"),
                     ["cargo", "fmt", "--all", "--", "--check"],
                     {**rust(), "rustfmt": ("cargo", "fmt", "--version")}, priority=20),
        "licenses": check("licenses", workspace_files(
            "Cargo.lock", "build.rs", "src/lib.rs", "LICENSE-APACHE", "LICENSE-MIT", "crates", "resources",
            "scripts/check-licenses.py", "scripts/license-inventory.json"),
            ["python3", "-B", "scripts/check-licenses.py"], {**rust(), **shell}, priority=20),
        "api": check("api", workspace_files(*LIBRARIES, *release_script, "scripts/check-api.py", "scripts/api_surface.py"),
                     ["bash", "scripts/check-release.sh", baseline, "--api-only"],
                     {**rust(), **shell, "nightly_cargo": rust("nightly")["cargo"],
                      "nightly_rustc": rust("nightly")["rustc"],
                      "public_api": ("cargo", "public-api", "--version"),
                      "semver_checks": ("cargo", "semver-checks", "--version")},
                     # The reports of the API review stay below this directory.
                     cache="target/graphics", against=f"crates.io-{baseline}"),
        "features": check("features", workspace_files(*LIBRARIES, *release_script),
                          ["bash", "scripts/check-release.sh", baseline, "--features-only"],
                          {**rust(), **compiler, "cargo_hack": ("cargo", "hack", "--version")},
                          cache="target/release-checks/features", compiles=True),
        "contracts": check("contracts", *linux_check("contracts"), {**rust(LINUX_RUST), **compiler},
                           cache="target/behavior/cargo", compiles=True, variables=hosted),
        "vulkan": check(
            "vulkan", *linux_check("vulkan"), {**rust(LINUX_RUST), **compiler},
            cache="target/gpu-portability", compiles=True, variables={
                **hosted, "CARGO_INCREMENTAL": "0", "CARGO_PROFILE_RELEASE_OPT_LEVEL": "0",
                "LIBGHOSTTY_VT_SYS_OPTIMIZE": "ReleaseFast"}),
        # The source archive comes from the Git index, so this check uses the checkout.
        "source": check("source", *linux_check("source"),
                        {**rust(LINUX_RUST), **shell, "git": ("git", "--version"), "tar": ("tar", "--version"),
                         "gzip": ("gzip", "--version"), "cc": compiler["cc"], "ld": compiler["ld"]},
                        cache="target/external-consumer", isolated=False, variables=hosted),
        "registry_contents": product(packaged, registry('contents "$GIHON_OUTPUT"'), packaging,
                                     isolated=False, outputs=[*crates, "index.json"]),
        "registry_consumer": check("registry-consumer", tuple(sorted(tracked(ROOT, (
            *registry_script, "Cargo.lock", "scripts/fixtures/registry-consumer",
            "crates/native/libghostty-vt-sys/native/inputs.rs")))),
            # Cargo identifies the local registry by its path, which must therefore stay the same.
            registry(f'consumer "$GIHON_DEP_registry_contents" {shlex.quote(str(ROOT / "target/registry-consumer"))}'),
            {**rust(), **compiler}, compiles=True, dependencies=["registry_contents"]),
        "registry": product(packaged, registry(
            'archives "$GIHON_DEP_registry_contents" "$GIHON_COMMIT" "$GIHON_OUTPUT"'), packaging,
            isolated=False, commit_bound=True, dependencies=["registry_contents"], outputs=[*crates, "SHA256SUMS"]),
        "registry_preflight": check("registry-preflight", tuple(sorted(registry_script)), registry("preflight"),
                                    packaging, isolated=False, against="crates.io", dependencies=["registry"]),
    }
