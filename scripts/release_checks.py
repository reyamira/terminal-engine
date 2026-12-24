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

from build_identity import SOURCES, probe
from cargo_inputs import digest, empty_files, settings_files, tracked, tree_digest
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
REGISTRY_SCRIPTS = ("scripts/registry_packages.py", "scripts/release_versions.py")
# The programs that a native compilation can run, also when an environment variable selects another one.
COMPILERS = ("cc", "cxx", "ar", "ld", "zig", "tic")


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


def registry_consumer_files(files=None):
    """Return the consumer's source closure without probing tools or declaring unrelated release products."""
    return input_files((*REGISTRY_SCRIPTS, "Cargo.lock", "scripts/fixtures/registry-consumer",
                        "crates/native/libghostty-vt-sys/native/inputs.rs"), files)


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
    # The public check-behavior.sh and check-gpu-portability.sh start a graph. Products run their producers directly.
    if name == "contracts":
        return (workspace_files(*LIBRARIES, "crates/remote", "crates/bindings/src", "tests",
                                "scripts/behavior-producer.sh", NATIVE_SCRIPT, files=files),
                ("bash", "scripts/behavior-producer.sh", "all"))
    if name == "vulkan":
        return (workspace_files(*ENGINE, "examples/gpu_portability", "scripts/gpu-portability-producer.sh", files=files),
                ("bash", "scripts/gpu-portability-producer.sh", "build"))
    if name == "source":
        return source_files(files), ("bash", "scripts/check-source-consumer.sh")
    raise ValueError(f"Unknown Linux check: {name}")


def build_tools(*parts, toolchain=None):
    """Identify the build settings, the Cargo configuration, the Rust toolchain and the selected programs."""
    return {"build": probe("settings", "cargo", f"rust={toolchain}" if toolchain else "rust", *parts)}


def products(version, manifests, baseline):
    """Return the Gihon fields of each check and registry product."""
    env = environment()
    target = f"{platform.machine()}-{sys.platform}"
    native = {"ghostty_archive": digest([("archive", Path(env["GHOSTTY_SOURCE_ARCHIVE"]))]),
              "ghostty_dependencies": tree_digest(env["GHOSTTY_ZIG_SYSTEM_DIR"])}
    shell = {"bash": ("bash", "--version"),
             "python": ("python3", "-I", "-c", "import sys; print(sys.version)")}
    native_tools = {**shell, "libc": ("ldd", "--version")}

    def product(files, command, tools, *, cache=None, isolated=True, compiles=False, **fields):
        # The probe runs where the producer runs, so a private tree needs its files.
        files = tuple(sorted({*files, *SOURCES}))
        # Each check has its own Cargo target directory, so checks that run together do not wait for a lock.
        prefix = [f"{name}={value}" for name, value in {
            "CARGO_TARGET_DIR": cache and ROOT / cache, **fields.pop("variables", {})}.items() if value]
        return {"generated": files, "command": ["env", *prefix, *command] if prefix else command,
                "tools": tools, "settings": native if compiles else {}, "target": target,
                **({"isolated": True, "empty_files": empty_files(ROOT, files)} if isolated else {}), **fields}

    def check(name, *arguments, against="none", **fields):
        # Declared inputs already identify the rules of a check. Change the label for a rule outside them.
        return product(*arguments, verify={"policy": f"{name}-v1", "baseline": against}, **fields)

    def registry(command):
        return ["bash", "-c", f"exec python3 -B scripts/registry_packages.py {command}"]

    release_script = ("scripts/check-release.sh", "scripts/release_versions.py", NATIVE_SCRIPT)
    crates = [f"{name}-{version}.crate" for name in published_names(manifests)]
    # Cargo lists package files with Git, so packaging uses the checkout.
    packaged = workspace_files(*ENGINE, "LICENSE-APACHE", "LICENSE-MIT", "examples", "tests", "crates/operations",
                               "crates/remote", *REGISTRY_SCRIPTS)
    packaging = {**build_tools(), **shell, "git": ("git", "--version")}
    hosted = {"RUSTUP_TOOLCHAIN": LINUX_RUST}
    return {
        # Cheap failures come first.
        "fmt": check("fmt", workspace_files("Cargo.lock", "build.rs", "src", "examples", "tests", "crates/native",
                                            "crates/vendor", "crates/operations", "crates/remote",
                                            "crates/bindings/src", "crates/bindings/examples"),
                     ["cargo", "fmt", "--all", "--", "--check"],
                     {**build_tools(), "rustfmt": ("cargo", "fmt", "--version")}, priority=20),
        "licenses": check("licenses", workspace_files(
            "Cargo.lock", "build.rs", "src/lib.rs", "LICENSE-APACHE", "LICENSE-MIT", "crates", "resources",
            "scripts/check-licenses.py", "scripts/license-inventory.json"),
            ["python3", "-B", "scripts/check-licenses.py"], {**build_tools(), **shell}, priority=20),
        "api": check("api", workspace_files(*LIBRARIES, *release_script, "scripts/check-api.py", "scripts/api_surface.py"),
                     ["bash", "scripts/check-release.sh", baseline, "--api-only"],
                     {**build_tools("rust=nightly"), **shell,
                      "public_api": ("cargo", "public-api", "--version"),
                      "semver_checks": ("cargo", "semver-checks", "--version")},
                     # The reports of the API review stay below this directory.
                     cache="target/graphics", against=f"crates.io-{baseline}"),
        "features": check("features", workspace_files(*LIBRARIES, *release_script),
                          ["bash", "scripts/check-release.sh", baseline, "--features-only"],
                          {**build_tools(*COMPILERS), **native_tools, "cargo_hack": ("cargo", "hack", "--version")},
                          cache="target/release-checks/features", compiles=True),
        "contracts": check("contracts", *linux_check("contracts"),
                           {**build_tools(*COMPILERS, "terminal", toolchain=LINUX_RUST), **native_tools},
                           cache="target/behavior/cargo", compiles=True, variables=hosted),
        "vulkan": check(
            "vulkan", *linux_check("vulkan"), {**build_tools(*COMPILERS, toolchain=LINUX_RUST), **native_tools},
            cache="target/gpu-portability", compiles=True, variables={
                **hosted, "CARGO_INCREMENTAL": "0", "CARGO_PROFILE_RELEASE_OPT_LEVEL": "0",
                "LIBGHOSTTY_VT_SYS_OPTIMIZE": "ReleaseFast"}),
        # The source archive comes from the Git index, so this check uses the checkout.
        "source": check("source", *linux_check("source"),
                        {**build_tools("cc", "ld", toolchain=LINUX_RUST), **shell, "git": ("git", "--version"),
                         "tar": ("tar", "--version"), "gzip": ("gzip", "--version")},
                        cache="target/external-consumer", isolated=False, variables=hosted),
        "registry_contents": product(packaged, registry('contents "$GIHON_OUTPUT"'), packaging,
                                     isolated=False, outputs=[*crates, "index.json"]),
        "registry_consumer": check("registry-consumer", registry_consumer_files(),
            # Cargo identifies the local registry by its path, which must therefore stay the same.
            registry(f'consumer "$GIHON_DEP_registry_contents" {shlex.quote(str(ROOT / "target/registry-consumer"))}'),
            {**build_tools(*COMPILERS), **native_tools}, compiles=True, dependencies=["registry_contents"]),
        "registry": product(packaged, registry(
            'archives "$GIHON_DEP_registry_contents" "$GIHON_COMMIT" "$GIHON_OUTPUT"'), packaging,
            isolated=False, commit_bound=True, dependencies=["registry_contents"], outputs=[*crates, "SHA256SUMS"]),
        "registry_preflight": check("registry-preflight", REGISTRY_SCRIPTS, registry("preflight"),
                                    packaging, isolated=False, against="crates.io", dependencies=["registry"]),
    }
