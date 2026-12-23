#!/usr/bin/env python3
"""List and verify the complete source inputs of every product.

`list` writes one path per line for scripts/package-source.sh.
`check` reports missing and unowned inputs without building.
`verify` compares an extracted source archive with this source tree.

A checkout supplies only files that Git tracks. An extracted archive supplies only the files
in its SOURCE-FILES list. No other file can enter an archive, whatever the ignore rules say.
A checkout also requires cached Cargo dependencies for the root package. Never downloads.
"""

import argparse
import filecmp
import os
from pathlib import Path
import subprocess
import sys

sys.dont_write_bytecode = True
from products import CONSUMERS
from release_versions import ROOT, workspace

# scripts/package-source.sh adds this list to each archive.
MANIFEST = "SOURCE-FILES"
# Shared inputs outside every Cargo package.
SUPPORT = (".gitignore", "Cargo.lock", "docs", "scripts")
# The hosted CI definitions and the website are not product source.
EXCLUDED = (".github", "website")
# These lockfiles belong to frozen release fixtures, not to current consumers.
FIXTURES = "scripts/fixtures"


def inside(path, directories):
    return any(path == directory or path.startswith(directory + "/") for directory in directories)


def git_files(*options):
    output = subprocess.check_output(["git", "-C", str(ROOT), "ls-files", "-z", *options])
    return set(os.fsdecode(output).split("\0")) - {""}


def require_regular(files):
    """Refuse absent files, links and paths that leave this source tree."""
    invalid = sorted(path for path in files
                     if "\n" in path or not (ROOT / path).is_relative_to(ROOT)
                     or (ROOT / path).resolve() != ROOT / path or not (ROOT / path).is_file())
    if invalid:
        raise ValueError(f"Recorded source files are missing or are not regular files: {invalid}")


def tracked_inventory():
    """Select the tracked files of every product. Refuse a tracked path or a lockfile without an owner."""
    members = {path.parent.relative_to(ROOT).as_posix() for path in workspace()} - {"."}
    packages = sorted(members.union(CONSUMERS))
    # The root package shares its directory with everything else, so Cargo selects its files.
    root = set(subprocess.check_output(
        ["cargo", "package", "--list", "--allow-dirty", "--offline", "--locked"], cwd=ROOT, text=True).splitlines())

    def owned(path):
        return path in root or inside(path, (*packages, *SUPPORT))

    # Before a commit, Git still lists the deleted files of a retired product. Skip only those:
    # a missing file that a product owns makes this tree incomplete.
    retired = {path for path in git_files("--deleted") if not owned(path)}
    tracked = {path for path in git_files("--cached") - retired if not inside(path, EXCLUDED)}
    if unowned := sorted(path for path in tracked if not owned(path)):
        raise ValueError("No product owns these tracked files. Add their Cargo package to the workspace or to "
                         f"products.CONSUMERS, or their path to SUPPORT: {unowned}")
    locked = {Path(path).parent.as_posix() for path in tracked
              if Path(path).name == "Cargo.lock" and not inside(path, (FIXTURES,))}
    if locked != {".", *CONSUMERS}:
        raise ValueError("Independent lockfiles differ from products.CONSUMERS: "
                         f"{sorted(locked ^ {'.', *CONSUMERS})}")
    # Only some packages ignore their Cargo target directory.
    targets = [f"--exclude=/{package}/target/" for package in packages]
    if left_out := sorted(filter(owned, git_files("--others", "--exclude-standard", *targets))):
        print(f"Warning: untracked files are not source inputs. Use git add for new source: {left_out}",
              file=sys.stderr)
    return tracked


def inventory():
    """Return the sorted source paths of this checkout or extracted archive."""
    if (ROOT / ".git").exists():
        files = tracked_inventory()
    elif (ROOT / MANIFEST).is_file():
        files = set((ROOT / MANIFEST).read_text().splitlines())
    else:
        raise ValueError(f"Source selection needs a Git checkout or the {MANIFEST} list of a source archive")
    require_regular(files)
    return sorted(files)


def manifest_text(files):
    return "".join(path + "\n" for path in files)


def verify(directory):
    """Require the same paths, bytes and executable bits. This does not check optional native inputs."""
    files = inventory()
    expected = {*files, MANIFEST}
    actual = {path.relative_to(directory).as_posix() for path in directory.rglob("*")
              if path.is_symlink() or not path.is_dir()}
    actual = {path for path in actual if not inside(path, ("native-inputs",))}
    if actual != expected:
        raise ValueError(f"Source archive differs: missing {sorted(expected - actual)}, "
                         f"unexpected {sorted(actual - expected)}")
    changed = [path for path in files
               if not filecmp.cmp(ROOT / path, directory / path, shallow=False)
               or os.access(ROOT / path, os.X_OK) != os.access(directory / path, os.X_OK)]
    if (directory / MANIFEST).read_text() != manifest_text(files):
        changed.append(MANIFEST)
    if changed:
        raise ValueError(f"Source archive content differs: {changed}")
    return files


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("list")
    commands.add_parser("check")
    commands.add_parser("verify").add_argument("directory", type=Path)
    args = parser.parse_args()
    try:
        if args.command == "list":
            sys.stdout.write(manifest_text(inventory()))
        elif args.command == "check":
            print(f"Source inventory is complete: {len(inventory())} files")
        else:
            print(f"Source archive is complete: {len(verify(args.directory.resolve(strict=True)))} files")
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Source inventory failed: {error}\n")


if __name__ == "__main__":
    main()
