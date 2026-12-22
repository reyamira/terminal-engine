#!/usr/bin/env python3
"""Serialize local build gates that share a Cargo target directory."""

import contextlib
import fcntl
import os
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parent.parent


@contextlib.contextmanager
def build_lock(root, env):
    target = Path(env.get("CARGO_TARGET_DIR", root / "target/graphics"))
    if not target.is_absolute():
        target = root / target
    target.mkdir(parents=True, exist_ok=True)
    path = target / ".terminal-engine-build.lock"
    # Shell descendants inherit the open file description, so nested gates can
    # reuse its flock instead of waiting on their own parent's lock.
    inherited = env.get("TE_BUILD_LOCK_FD", "")
    if inherited.isdecimal():
        descriptor = int(inherited)
        try:
            same_file = os.path.samestat(os.fstat(descriptor), path.stat())
        except OSError:
            same_file = False
        if same_file:
            fcntl.flock(descriptor, fcntl.LOCK_EX)
            yield descriptor
            return
    with path.open("a") as stream:
        fcntl.flock(stream, fcntl.LOCK_EX)
        yield stream.fileno()


def main():
    if len(sys.argv) < 2:
        print("Usage: python3 scripts/build_lock.py COMMAND [ARGUMENT ...]", file=sys.stderr)
        return 2
    with build_lock(ROOT, os.environ) as descriptor:
        os.set_inheritable(descriptor, True)
        os.environ["TE_BUILD_LOCK_FD"] = str(descriptor)
        os.execvp(sys.argv[1], sys.argv[1:])


if __name__ == "__main__":
    sys.exit(main())
