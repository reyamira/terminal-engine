"""Cargo input discovery and digest-only external configuration identities."""

import hashlib
from pathlib import Path
import subprocess
import tomllib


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
            candidates = [(package / path).as_posix() for path in paths]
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


def tree_digest(path):
    path = Path(path)
    if not path.is_dir():
        raise ValueError("Dependency inputs must name an existing directory")
    files = []
    for entry in path.rglob("*"):
        if entry.is_symlink():
            raise ValueError("Dependency inputs must not contain symbolic links")
        if entry.is_file():
            files.append((entry.relative_to(path).as_posix(), entry))
    return digest(files)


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


def configuration_digest(environment, root, trees):
    """Hash supported external Cargo configuration and reject untracked source overrides."""
    root, trees = Path(root).resolve(), Path(trees).resolve()
    files = []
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
    return digest(files)
