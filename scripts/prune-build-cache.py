#!/usr/bin/env python3
"""Prune stale Cargo build units from the current checkout on Linux."""

import argparse
from contextlib import contextmanager, ExitStack
import fcntl
import math
from itertools import chain
import os
from pathlib import Path
import re
import shutil
import stat
import sys
import time
from typing import NamedTuple

GIB = 1024**3
PROFILES = ("debug", "release")
LOCKS = (".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock")
LOCAL_FILESYSTEMS = {"btrfs", "ext2", "ext3", "ext4", "overlay", "tmpfs", "xfs", "zfs"}
TAG = b"Signature: 8a477f597d28d172789f06886806bc55\n"
CRATE = r"[A-Za-z0-9][A-Za-z0-9_-]*"
HASH = r"[0-9a-f]{16}"
TRIPLE = re.compile(
    r"(?:aarch64\w*|arm\w*|avr|bpf\w*|csky|hexagon|i[356]86|loongarch\w*|m68k|"
    r"mips\w*|msp430|nvptx64|amdgcn|powerpc\w*|riscv\w*|s390x|sparc\w*|"
    r"thumb[\w.]+|wasm\w*|x86_64h?|xtensa)(?:-[a-z0-9_]+)+", re.ASCII
)
DIR_FLAGS = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
FILE_FLAGS = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK


class Unit(NamedTuple):
    used: float
    path: Path
    size: int
    inode: tuple[int, int]
    kind: tuple[str, str]


@contextmanager
def opened(name, flags, parent=None):
    fd = os.open(name, flags, dir_fd=parent)
    try:
        yield fd
    finally:
        os.close(fd)


def metadata(fd, name):
    return os.stat(name, dir_fd=fd, follow_symlinks=False)


def identity(info):
    return info.st_dev, info.st_ino


def file_prefix(fd, name, length):
    # Reading a marker must not make the unit appear recently used.
    with opened(name, FILE_FLAGS | os.O_NOATIME, fd) as marker:
        if not stat.S_ISREG(os.fstat(marker).st_mode):
            return b""
        return os.read(marker, length)


def safe_mount(target):
    # Cargo skips locking on NFS. Do not cross mounts below the checkout's
    # target path, including bind mounts (which may have the same st_dev).
    with opened(".", DIR_FLAGS) as fd:
        info = Path(f"/proc/self/fdinfo/{fd}").read_text()
    cwd_mount = re.search(r"^mnt_id:\s*(\d+)$", info, re.M)
    filesystem = None
    for line in Path("/proc/self/mountinfo").read_bytes().splitlines():
        left, right = line.split(b" - ", 1)
        fields = left.split()
        mount_path = Path(os.fsdecode(re.sub(rb"\\([0-7]{3})", lambda m: bytes([int(m[1], 8)]), fields[4])))
        if target == mount_path or target in mount_path.parents:
            return False
        if cwd_mount and fields[0].decode() == cwd_mount[1]:
            filesystem = right.split()[0].decode()
    return filesystem in LOCAL_FILESYSTEMS


def cache_tag(fd):
    try:
        return file_prefix(fd, "CACHEDIR.TAG", len(TAG)) == TAG
    except OSError:
        return False


def lock_profile(stack, profile):
    locks = {}
    for name in LOCKS:
        try:
            fd = stack.enter_context(opened(name, FILE_FLAGS, profile))
        except FileNotFoundError:
            continue
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_size != 0:
            raise ValueError(f"invalid Cargo lock: {name}")
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        locks[name] = identity(info)
    if LOCKS[0] not in locks:
        raise ValueError("missing Cargo compatibility lock")
    return locks


def current_locks(profile):
    locks = {}
    for name in LOCKS:
        try:
            locks[name] = identity(metadata(profile, name))
        except FileNotFoundError:
            pass
    return locks


def marker_kind(fingerprint):
    for name in os.listdir(fingerprint):
        if not re.fullmatch(r"(?:lib|bin|test|example|doc|build-script|run-build-script)-[\w-]+", name, re.ASCII):
            continue
        try:
            detail = metadata(fingerprint, name + ".json")
            if stat.S_ISREG(detail.st_mode) and re.fullmatch(HASH.encode(), file_prefix(fingerprint, name, 17)):
                return name, max(activity(detail), activity(metadata(fingerprint, name)))
        except OSError:
            continue
    return None


def check_unit(unit, profile, path, legacy):
    if legacy:
        with opened(".fingerprint", DIR_FLAGS, profile) as fingerprints:
            with opened(path.name, DIR_FLAGS, fingerprints) as fingerprint:
                marker = marker_kind(fingerprint)
        if not marker:
            return None
        kind, _ = marker
        if kind == "run-build-script-build-script-build":
            out = os.fsencode(Path.cwd() / path / "out")
            if file_prefix(unit, "root-output", len(out) + 2).removesuffix(b"\n") != out:
                return None
            if not stat.S_ISDIR(metadata(unit, "out").st_mode):
                return None
            if set(os.listdir(unit)) - {"out", "output", "root-output", "stderr", "invoked.timestamp"}:
                return None
        elif kind == "build-script-build-script-build":
            if not stat.S_ISREG(metadata(unit, "build-script-build").st_mode):
                return None
            key = path.name[-16:]
            if any(not re.fullmatch(rf"build[-_]script[-_]build(?:-{key})?(?:\.d)?", name)
                   for name in os.listdir(unit)):
                return None
        else:
            return None
        return marker
    if not stat.S_ISDIR(metadata(unit, "out").st_mode):
        return None
    if set(os.listdir(unit)) - {"out", "fingerprint", "run", ".cargo-unit-lock"}:
        return None
    with opened("fingerprint", DIR_FLAGS, unit) as fingerprint:
        return marker_kind(fingerprint)


def raise_error(error):
    raise error


def activity(info):
    # Directory scans update directory atime, not regular file atime.
    return max(info.st_mtime, info.st_atime) if stat.S_ISREG(info.st_mode) else info.st_mtime


def measure_unit(unit):
    root = os.fstat(unit)
    size, used = root.st_blocks * 512, activity(root)
    linked = {}
    for _, dirs, files, fd in os.fwalk(".", dir_fd=unit, onerror=raise_error):
        for name in chain(dirs, files):
            info = metadata(fd, name)
            if info.st_dev != root.st_dev or stat.S_IFMT(info.st_mode) not in (stat.S_IFDIR, stat.S_IFREG, stat.S_IFLNK):
                raise ValueError("unrecognized filesystem entry")
            used = max(used, activity(info))
            blocks = info.st_blocks * 512
            if stat.S_ISREG(info.st_mode) and info.st_nlink > 1:
                count = linked.get(info.st_ino, 0) + 1
                linked[info.st_ino] = count
                # Count the blocks only if all hard links are inside this unit.
                if count == info.st_nlink:
                    size += blocks
            else:
                size += blocks
    return size, used


def profile_units(profile, build, path, modern):
    for name in os.listdir(build):
        if not re.fullmatch(CRATE, name, re.ASCII):
            continue
        legacy = re.fullmatch(rf"({CRATE})-{HASH}", name, re.ASCII)
        try:
            with opened(name, DIR_FLAGS, build) as crate:
                if legacy:
                    result = inspect_unit(crate, profile, path / name, legacy[1], True)
                    if result:
                        yield result
                if modern:
                    for key in os.listdir(crate):
                        if not re.fullmatch(HASH, key):
                            continue
                        try:
                            with opened(key, DIR_FLAGS, crate) as unit:
                                result = inspect_unit(unit, profile, path / name / key, name, False)
                                if result:
                                    yield result
                        except OSError:
                            continue
        except OSError:
            continue


def inspect_unit(unit, profile, path, crate, legacy):
    try:
        marker = check_unit(unit, profile, path, legacy)
        if marker:
            kind, last_use = marker
            size, used = measure_unit(unit)
            return Unit(max(used, last_use), path, size, identity(os.fstat(unit)), (crate, kind))
    except (OSError, ValueError):
        pass
    return None


def profile_activity(profile, build):
    used = max(activity(os.fstat(profile)), activity(os.fstat(build)))
    for name in os.listdir(profile):
        if name not in LOCKS:
            used = max(used, activity(metadata(profile, name)))
    # In the legacy layout Cargo reads dependencies and fingerprints here.
    for name in ("deps", ".fingerprint"):
        try:
            with opened(name, DIR_FLAGS, profile) as directory:
                for entry in os.listdir(directory):
                    used = max(used, activity(metadata(directory, entry)))
        except FileNotFoundError:
            pass
    return used


def scan_profiles(stack):
    try:
        target = stack.enter_context(opened("target", DIR_FLAGS))
    except FileNotFoundError:
        return
    for variant in ("", "graphics", "packaging", "bench"):
        path = Path("target") / variant
        try:
            with ExitStack() as roots:
                base = roots.enter_context(opened(variant, DIR_FLAGS, target)) if variant else target
                if not cache_tag(base):
                    continue
                yield from scan_root(stack, base, path)
                for name in os.listdir(base):
                    if TRIPLE.fullmatch(name):
                        try:
                            with opened(name, DIR_FLAGS, base) as triple:
                                if cache_tag(triple):
                                    yield from scan_root(stack, triple, path / name)
                        except OSError:
                            continue
        except (NotADirectoryError, FileNotFoundError):
            continue


def scan_root(stack, root, path):
    for name in PROFILES:
        profile_path = path / name
        try:
            with ExitStack() as handles:
                profile = handles.enter_context(opened(name, DIR_FLAGS, root))
                build = handles.enter_context(opened("build", DIR_FLAGS, profile))
                lock_ids = lock_profile(handles, profile)
                units = list(profile_units(profile, build, profile_path / "build", LOCKS[1] in lock_ids))
                used = max(profile_activity(profile, build), max((unit.used for unit in units), default=0))
                stack.enter_context(handles.pop_all())
                yield units, used, profile, build, lock_ids
        except (NotADirectoryError, FileNotFoundError):
            continue
        except BlockingIOError:
            print(f"Skipped {profile_path}: Cargo lock is busy", file=sys.stderr)
        except (OSError, ValueError) as error:
            print(f"Skipped {profile_path}: {error}", file=sys.stderr)


def prune(args):
    target = Path.cwd() / "target"
    if not safe_mount(target) or not shutil.rmtree.avoids_symlink_attacks:
        raise ValueError("cannot verify safe local filesystem access")
    cutoff = time.time() - args.min_age_days * 86400
    total = 0
    eligible = []
    with ExitStack() as locks:
        for units, used, profile, build, lock_ids in scan_profiles(locks):
            total += sum(unit.size for unit in units)
            if used >= cutoff:
                continue
            # Cache hits need not update mtime, and this checkout can use noatime.
            # Retain the newest successful unit of each crate and target kind.
            newest = set()
            for unit in sorted(units, reverse=True):
                if unit.kind in newest and unit.size:
                    eligible.append((unit, profile, build, lock_ids))
                newest.add(unit.kind)
        budget = args.budget_gib * GIB
        print(f"Managed: {total / GIB:.2f} GiB; budget: {args.budget_gib:g} GiB")
        for unit, profile, build, lock_ids in sorted(eligible):
            if total <= budget:
                break
            if current_locks(profile) != lock_ids:
                raise ValueError(f"Cargo locks changed for {unit.path}")
            parts = unit.path.parts
            modern = bool(re.fullmatch(HASH, parts[-1]))
            with ExitStack() as removal:
                parent = removal.enter_context(opened(parts[-2], DIR_FLAGS, build)) if modern else build
                info = metadata(parent, unit.path.name)
                if not stat.S_ISDIR(info.st_mode) or identity(info) != unit.inode:
                    raise ValueError(f"unit changed: {unit.path}")
                if args.apply:
                    shutil.rmtree(unit.path.name, dir_fd=parent)
            print(f"{'Removed' if args.apply else 'Would remove'} {unit.path} ({unit.size / GIB:.2f} GiB)")
            total -= unit.size
        if total > budget:
            print(f"Remaining managed size: {total / GIB:.2f} GiB. The budget cannot be met safely.")


def nonnegative(text):
    number = float(text)
    if not math.isfinite(number) or number < 0:
        raise argparse.ArgumentTypeError("must be finite and non-negative")
    return number


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--apply", action="store_true", help="remove eligible units (default: dry run)")
    parser.add_argument("--budget-gib", type=nonnegative, default=48, help="maximum managed GiB (default: 48)")
    parser.add_argument("--min-age-days", type=nonnegative, default=7, help="minimum inactive days (default: 7)")
    args = parser.parse_args()
    try:
        prune(args)
    except (OSError, ValueError) as error:
        parser.exit(1, f"Cache pruning stopped: {error}\n")


if __name__ == "__main__":
    main()
