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
# Gihon gives this variable a new value for each command, whatever the caller sets.
COMMAND = "TE_COMMAND_ID"
FLAG_VARIABLES = re.compile(
    r"(CARGO_(ENCODED|BUILD|TARGET_.+|PROFILE_.+)_)?RUST(DOC)?FLAGS|(HOST_|TARGET_)?(C|CXX|CPP|LD|AR)FLAGS(_.+)?|TE_NATIVE_CFLAGS")
TARGET_VARIABLES = ("CARGO_BUILD_TARGET", "TARGET", "TE_BUILD_TARGET")
# Variables that make a tool load files, or search directories for them.
OPAQUE_VARIABLES = re.compile(
    r"LD_PRELOAD|LD_LIBRARY_PATH|DYLD_.+|LIBRARY_PATH|CPATH|(C|CPLUS|OBJC)_INCLUDE_PATH|GCC_EXEC_PREFIX|COMPILER_PATH|"
    r"BINDGEN_EXTRA_CLANG_ARGS(_.+)?|(HOST_|TARGET_)?PKG_CONFIG(_(PATH|LIBDIR|SYSROOT_DIR)(_.+)?)?|"
    r"NODE_OPTIONS|NODE_PATH|LIBCLANG_PATH|CMAKE_.+|ZIG_LIB_DIR")
# Flags that name no file. Keep this list short and exact: each other flag only stops reuse by later commands.
RUST_SPLIT_FLAGS = ("-C", "--codegen", "--cfg", "-A", "-D", "-W")
PLAIN_FLAG = re.compile(
    r"(-C|--codegen=?)(opt-level|target-cpu|target-feature|debuginfo|debug-assertions|overflow-checks|codegen-units|lto|"
    r"panic|strip|force-frame-pointers|relocation-model)(=[\w.,+-]*)?|--cfg=?[\w=\"-]+|--cap-lints=\w+|"
    r"-O[0-3sgz]?|-Ofast|-g[0-3]?|-ggdb[0-3]?|-gdwarf-[2-5]|-[ADUW]\w[\w:-]*(=[\w-]*)?|-std=[\w+:]+|"
    r"-m(arch|tune|cpu)=[\w.+-]+|-m(32|64)|-pipe|-pthread|-f(PIC|pic|PIE|pie)|-f(no-)?(omit-frame-pointer|"
    r"strict-aliasing|exceptions|plt|function-sections|data-sections|stack-clash-protection|cf-protection)|"
    r"-fstack-protector(-strong|-all)?|-flto(=(auto|thin|full))?")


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


def opaque_flags(flags, split=()):
    """Return whether these compiler flags can name content that no identity covers. Unknown flags count.

    SPLIT names the flags that take the next word as their value.
    """
    flags = iter(flags)
    return any(not PLAIN_FLAG.fullmatch(flag + next(flags, "") if flag in split else flag) for flag in flags)


def _opaque_command(words, environment):
    """Return whether an argument is neither a program, which has its own identity, nor a plain flag."""
    return any(opaque_flags([word]) and not find_program(word, environment) for word in words[1:])


def _opaque_variable(name, value, environment):
    if any(pattern.fullmatch(name) for pattern in PROGRAM_VARIABLES.values()):
        return _opaque_command(command_words(value, environment), environment)
    if name in TARGET_VARIABLES:
        return _custom_target(value)
    if FLAG_VARIABLES.fullmatch(name):
        # This also splits at the separator of the encoded Cargo variables.
        return opaque_flags(value.split(), RUST_SPLIT_FLAGS if "RUST" in name else ())
    return bool(OPAQUE_VARIABLES.fullmatch(name))


def _custom_target(value):
    return any("/" in target or "\\" in target or target.endswith(".json") for target in _words(value))


def _opaque_settings(path, environment):
    """Yield the settings of this Cargo configuration that can bring in content that no identity covers."""
    config = tomllib.loads(path.read_text())
    build, targets = config.get("build", {}), config.get("target", {})
    yield from ({"include", "host"} & config.keys())
    yield from (f"build.{key}" for key in ("rustc", "rustdoc") if build.get(key))
    yield from (f"profile.{name}.rustflags" for name, profile in config.get("profile", {}).items() if "rustflags" in profile)
    if _custom_target(build.get("target")):
        yield "build.target"
    for name, table in (("build", build), *((f"target.{name}", table) for name, table in targets.items())):
        yield from (f"{name}.{key}" for key in ("rustflags", "rustdocflags")
                   if opaque_flags(_words(table.get(key)), RUST_SPLIT_FLAGS))
        if name != "build":
            if _opaque_command(_words(table.get("runner")), environment):
                yield f"{name}.runner"
            # A table replaces the build script of a native library.
            yield from (f"{name}.{key}" for key, value in table.items() if isinstance(value, dict))
    for name, value in config.get("env", {}).items():
        value = value["value"] if isinstance(value, dict) else value
        if value and (name == "PATH" or _opaque_variable(name, value, environment)):
            yield f"env.{name}"


def opaque_inputs(environment, root):
    """Name the settings that can bring in content that no identity covers, for example a library in RUSTFLAGS.

    A build with such a setting works, but only its own command can use the result again.
    """
    external, internal = configuration_files(environment, root, root)
    return sorted({*opaque_variables(environment),
                   *(f"{name} in the Cargo configuration" for path in (*external, *internal)
                     for name in _opaque_settings(path, environment))})


def opaque_variables(environment):
    return [name for name, value in sorted(environment.items()) if value and _opaque_variable(name, value, environment)]


def command_identity(environment):
    """Return the value that is the same in all graphs and probes of one command, and new in the next command."""
    if not environment.get(COMMAND):
        raise ValueError(f"Build settings name inputs without an identity, and {COMMAND} does not identify this command")
    return environment[COMMAND]


def find_program(name, environment, base="."):
    """Return the path of a program, or None. Cargo starts a relative path from BASE."""
    path = shutil.which(str(Path(base, name)) if "/" in name or os.sep in name else name, path=environment.get("PATH"))
    return Path(path) if path else None


def command_words(command, environment):
    """Split a command into words, unless the whole value names a program, for example one with a space in its path."""
    if shutil.which(command, path=environment.get("PATH")):
        return [command]
    return shlex.split(command, posix=os.name != "nt")


def _words(value):
    """Split a Cargo setting that is a string or a list."""
    return value.split() if isinstance(value, str) else list(value or ())


def _selected_programs(path, environment):
    """Return each program that this Cargo configuration selects, or None in place of one that does not exist."""
    config, base = tomllib.loads(path.read_text()), path.parent.parent
    build = config.get("build", {})
    commands = [[build[key]] for key in ("rustc-wrapper", "rustc-workspace-wrapper") if build.get(key)]
    for target in config.get("target", {}).values():
        commands += [[target[key]] for key in ("linker", "ar") if target.get(key)]
        commands.append(_words(target.get("runner")))
    for name, value in config.get("env", {}).items():
        relative = isinstance(value, dict) and value.get("relative")
        value = value["value"] if isinstance(value, dict) else value
        if value and any(pattern.fullmatch(name) for pattern in PROGRAM_VARIABLES.values()):
            commands.append([str(base / value)] if relative else command_words(value, environment))
    programs = []
    for command in filter(None, commands):
        programs.append(find_program(command[0], environment, base))
        # A wrapper such as ccache has the real compiler as an argument.
        programs += filter(None, (find_program(word, environment) for word in command[1:]))
    return programs


def _validate_configuration(path):
    config = tomllib.loads(path.read_text())
    if config.get("paths"):
        raise ValueError("Artifact builds do not support Cargo path overrides")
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


def configuration_files(environment, root, trees):
    """Return the Cargo configuration files of the user and the parents of TREES, and those of ROOT itself."""
    root, trees = Path(root).resolve(), Path(trees).resolve()
    homes = [Path(environment.get("CARGO_HOME", str(Path(environment["HOME"]) / ".cargo")))]
    # Cargo reads the configuration of every parent of a private input tree.
    homes += [parent / ".cargo" for parent in (trees, *trees.parents) if parent != root]
    return tuple([path for home in directories for name in ("config", "config.toml") if (path := home / name).is_file()]
                 for directories in (homes, [root / ".cargo"]))


def configuration_digest(environment, root, trees):
    """Hash the external Cargo configuration and the programs that any configuration of ROOT selects.

    Reject source overrides. Include the current command if a setting can bring in content without an identity.
    """
    external, internal = configuration_files(environment, root, trees)
    for path in (*external, *internal):
        _validate_configuration(path)
    programs = [program for path in (*external, *internal) for program in _selected_programs(path, environment)]
    content = digest([*((f"configuration_{index:04}", path) for index, path in enumerate(external)),
                      *((f"program_{index:04}", path) for index, path in enumerate(programs) if path)])
    if any(True for path in (*external, *internal) for _name in _opaque_settings(path, environment)):
        content = hashlib.sha256(f"{content} {command_identity(environment)}".encode()).hexdigest()
    return content
