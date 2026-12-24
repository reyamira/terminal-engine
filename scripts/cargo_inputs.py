"""Cargo input discovery and digest-only external configuration identities."""

import hashlib
import json
import os
from pathlib import Path
import posixpath
import re
import shlex
import shutil
import subprocess
import tomllib

# Variables that select a program of a build. Build scripts read CC, HOST_CC, TARGET_CC and CC_x86_64-unknown-linux-gnu.
# The excluded names are options of the `cc` package.
PROGRAM_VARIABLES = {
    **{kind: re.compile(rf"(HOST_|TARGET_)?{name}|{name}_(?!ENABLE_|FORCE_|KNOWN_|SHELL_).+") for kind, name in
       (("cc", "CC"), ("cxx", "CXX"), ("ar", "AR"))},
    "ld": re.compile(r"LD|RUSTC_LINKER|CARGO_TARGET_.+_(LINKER|RUNNER)"),
    "rust": re.compile(r"RUSTC|RUSTDOC|RUSTC_(WORKSPACE_)?WRAPPER|CARGO_BUILD_(RUSTC|RUSTDOC|RUSTC_(WORKSPACE_)?WRAPPER)"),
    "zig": re.compile("ZIG"), "tic": re.compile("TIC"),
}


def tracked(root, paths):
    """Expand indexed directories without ignored output or private local files."""
    root = Path(root).resolve()
    files = set()
    for name in paths:
        path = root / name
        if path.is_dir():
            result = subprocess.check_output(["git", "ls-files", "-z", "--cached", "--", name], cwd=root)
            selected = set(result.decode().rstrip("\0").split("\0")) if result else set()
            if not selected:
                raise ValueError(f"No tracked producer inputs in {name}")
            unknown = subprocess.check_output(
                ["git", "ls-files", "-z", "--others", "--exclude-standard", "--", name], cwd=root)
            if unknown:
                raise ValueError(f"Untracked producer input below {name}; add it to the source index first")
            files.update(selected)
        else:
            # Exact declarations permit reviewed producer changes before commit.
            files.add(name)
    for name in files:
        path = root / name
        if not path.is_file() or path.resolve() != path.absolute():
            raise ValueError(f"Producer input must be a regular, symlink-free file: {name}")
    return files


def manifests(root, *entries):
    """Return each entry and its path dependency manifests, including optional dependencies."""
    root = Path(root).resolve()
    pending, found = list(entries), set()
    while pending:
        name = pending.pop()
        if name in found:
            continue
        found.add(name)
        manifest = root / name
        data = tomllib.loads(manifest.read_text())
        for replacements in (data.get("replace", {}), *data.get("patch", {}).values()):
            if any(isinstance(value, dict) and "path" in value for value in replacements.values()):
                raise ValueError("Artifact builds do not support Cargo path patches or replacements")
        for table in (data, *data.get("target", {}).values()):
            for section in ("dependencies", "dev-dependencies", "build-dependencies"):
                for dependency in table.get(section, {}).values():
                    if isinstance(dependency, dict) and "path" in dependency:
                        path = (manifest.parent / dependency["path"] / "Cargo.toml").resolve()
                        pending.append(path.relative_to(root).as_posix())
    return found


def settings_files(root, manifests):
    """Return in-checkout Cargo configuration and toolchain selectors for these manifests."""
    root = Path(root).resolve()
    files = set()
    for manifest in manifests:
        directory = Path(manifest).parent
        for parent in (directory, *directory.parents):
            for name in (".cargo/config.toml", ".cargo/config", "rust-toolchain.toml", "rust-toolchain"):
                candidate = parent / name
                if (root / candidate).is_file():
                    if name.startswith(".cargo/"):
                        _validate_configuration(root / candidate)
                        # Cargo reads this file only from inside its directory, so no fixed identity can cover it.
                        if parent != Path(".") and _selected_programs(root / candidate, os.environ):
                            raise ValueError(f"Select build programs in the root Cargo configuration, not in {candidate}")
                    files.add(candidate.as_posix())
    return files


def empty_files(root, files):
    """Declare omitted Cargo targets as empty files in the owned input tree."""
    root = Path(root).resolve()
    selected = set(files)
    empty = set()
    for name in sorted(path for path in selected if path.endswith("Cargo.toml")):
        package = Path(name).parent
        data = tomllib.loads((root / name).read_text())
        if "package" not in data:
            continue
        targets = []
        if "lib" in data or (root / package / "src/lib.rs").is_file():
            targets.append([data.get("lib", {}).get("path", "src/lib.rs")])
        for kind, directory in (("bin", "src/bin"), ("example", "examples"), ("test", "tests"), ("bench", "benches")):
            for target in data.get(kind, ()):
                stem = f"{directory}/{target['name']}"
                targets.append([target["path"]] if "path" in target else [f"{stem}.rs", f"{stem}/main.rs"])
        program = data["package"].get("default-run")
        if program and all(target["name"] != program for target in data.get("bin", ())):
            default = ["src/main.rs"] if program == data["package"]["name"] else []
            targets.append([*default, f"src/bin/{program}.rs", f"src/bin/{program}/main.rs"])
        build = data["package"].get("build")
        if isinstance(build, str) or "links" in data["package"]:
            targets.append([build if isinstance(build, str) else "build.rs"])
        for paths in targets:
            # A target can lie beside its package, for example ../shared/main.rs, but never outside the source root.
            candidates = [posixpath.normpath((package / path).as_posix()) for path in paths]
            if any(path.startswith(("../", "/")) for path in candidates):
                raise ValueError(f"A Cargo target of {name} leaves the source root")
            if not selected.intersection(candidates):
                empty.add(candidates[0])
    return tuple(sorted(empty))


def digest(files):
    """Hash named file bytes and executable bits without exposing paths or contents."""
    result = hashlib.sha256()
    for name, path in sorted(files):
        result.update(name.encode() + b"\0")
        with path.open("rb") as stream:
            result.update(hashlib.file_digest(stream, "sha256").digest())
        result.update(b"1" if path.stat().st_mode & 0o111 else b"0")
    return result.hexdigest()


def tree_digest(path, skip=lambda name: False):
    """Identify all content below a directory. Refuse a link to content outside, which can change unseen.

    SKIP names files that no build reads, by their path below the directory.
    """
    path = Path(path)
    if not path.is_dir():
        raise ValueError("Dependency inputs must name an existing directory")
    root, files, links = os.path.realpath(path), [], []
    for entry in path.rglob("*"):
        name = entry.relative_to(path).as_posix()
        if entry.is_symlink():
            target = os.path.realpath(entry)
            if not os.path.exists(target) or os.path.commonpath((root, target)) != root:
                raise ValueError("Dependency inputs must not contain broken links or links to content outside")
            # The target has its own entry, so the link needs only its text.
            links.append((name, os.readlink(entry)))
        elif entry.is_file() and not skip(name):
            files.append((name, entry))
    content = digest(files)
    return hashlib.sha256(json.dumps([content, sorted(links)]).encode()).hexdigest() if links else content


def flag_linkers(flags):
    """Return the possible program names of each linker that these rustc flags select."""
    linkers, flags = [], iter(flags)
    for flag in flags:
        if flag in ("-C", "--codegen"):
            option = next(flags, "")
        elif flag.startswith(("-C", "--codegen=")):
            option = flag.removeprefix("--codegen=").removeprefix("-C")
        else:
            continue
        name, _, value = option.partition("=")
        if name == "linker":
            linkers.append((value,))
        elif name in ("link-arg", "link-args"):
            for argument in value.split():
                option, _, linker = argument.partition("=")
                if option == "--ld-path":
                    linkers.append((linker,))
                elif option == "-fuse-ld":
                    linkers.append((linker,) if "/" in linker else (f"ld.{linker}", f"ld64.{linker}", linker))
    return linkers


def find_program(names, base, environment):
    """Return the path of the first program that exists. Cargo starts a relative path from BASE."""
    for name in names:
        path = shutil.which(str(Path(base, name)) if "/" in name or os.sep in name else name,
                            path=environment.get("PATH"))
        if path:
            return Path(path)
    raise ValueError(f"A selected build program does not exist: {names[0]}")


def command_words(command, environment):
    """Split a command into words, unless the whole value names a program, for example one with a space in its path."""
    if shutil.which(command, path=environment.get("PATH")):
        return [command]
    return shlex.split(command, posix=os.name != "nt")


def _words(value):
    return value.split() if isinstance(value, str) else list(value or ())


def _selected_programs(path, environment):
    """Return the paths of all programs that this Cargo configuration makes a build start."""
    config, base = tomllib.loads(path.read_text()), path.parent.parent
    build = config.get("build", {})
    commands = [[build[key]] for key in ("rustc-wrapper", "rustc-workspace-wrapper") if build.get(key)]
    flags = _words(build.get("rustflags"))
    for target in config.get("target", {}).values():
        commands += [[target[key]] for key in ("linker", "ar") if target.get(key)]
        commands.append(_words(target.get("runner")))
        flags += _words(target.get("rustflags"))
    for name, value in config.get("env", {}).items():
        relative = isinstance(value, dict) and value.get("relative")
        value = value["value"] if isinstance(value, dict) else value
        if value and any(pattern.fullmatch(name) for pattern in PROGRAM_VARIABLES.values()):
            commands.append([str(base / value)] if relative else command_words(value, environment))
    programs = [find_program(names, base, environment) for names in flag_linkers(flags)]
    for command in filter(None, commands):
        programs.append(find_program(command[:1], base, environment))
        # A wrapper such as ccache has the real compiler as an argument.
        programs += [Path(found) for word in command[1:] if (found := shutil.which(word, path=environment.get("PATH")))]
    return programs


def _validate_configuration(path):
    config = tomllib.loads(path.read_text())
    if config.get("paths"):
        raise ValueError("Artifact builds do not support Cargo path overrides")
    if config.get("include"):
        raise ValueError("Builds do not support included Cargo configuration files; put the settings in one file")
    if {"rustc", "rustdoc"} & config.get("build", {}).keys():
        raise ValueError("Select the compiler with RUSTC, RUSTDOC or a rustup toolchain, not in a Cargo configuration")
    if "PATH" in config.get("env", {}):
        raise ValueError("Builds do not support PATH in a Cargo configuration")
    if any(isinstance(value, dict) for target in config.get("target", {}).values() for value in target.values()):
        raise ValueError("Builds do not support Cargo overrides of native library build scripts")
    for source in config.get("source", {}).values():
        if any(key in source for key in ("directory", "local-registry", "replace-with")):
            raise ValueError("Artifact builds do not support Cargo source replacements")
        if any(str(source.get(key, "")).startswith("file:") for key in ("registry", "git")):
            raise ValueError("Artifact builds do not support local Cargo sources")
    for registry in config.get("registries", {}).values():
        if str(registry.get("index", "")).startswith(("file:", "sparse+file:")):
            raise ValueError("Artifact builds do not support local Cargo registries")
    for replacements in config.get("patch", {}).values():
        if any(isinstance(value, dict) and "path" in value for value in replacements.values()):
            raise ValueError("Artifact builds do not support Cargo path patches")


def configuration_digest(environment, root, trees):
    """Hash the external Cargo configuration and the programs that any configuration of ROOT selects.

    Reject source overrides and settings whose effect this identity cannot cover.
    """
    root, trees = Path(root).resolve(), Path(trees).resolve()
    files, tracked_files = [], []
    cargo_home = Path(environment.get("CARGO_HOME", str(Path(environment["HOME"]) / ".cargo")))
    for name in ("config", "config.toml"):
        if (cargo_home / name).is_file():
            _validate_configuration(cargo_home / name)
            files.append(("cargo_home/" + name, cargo_home / name))
    # Cargo reads the configuration of every parent of a private input tree.
    for level, parent in enumerate((trees, *trees.parents)):
        for name in ("config", "config.toml"):
            path = parent / ".cargo" / name
            if path.is_file():
                _validate_configuration(path)
                files.append((f"ancestor_{level}/" + name, path))
    for name in ("config", "config.toml"):
        path = root / ".cargo" / name
        if path.is_file():
            _validate_configuration(path)
            tracked_files.append(path)
    programs = [program for path in (*(path for _name, path in files), *tracked_files)
                for program in _selected_programs(path, environment)]
    return digest([*files, *((f"program_{index:04}", program) for index, program in enumerate(programs))])
