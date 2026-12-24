"""Reuse the results of earlier Gihon builds, including builds that failed or were interrupted.

Gihon trusts only the pins that its caller supplies. This module keeps the pins of this machine's own builds
in one file outside the store. Gihon decides which products still match, and schedules the others.
"""

import contextlib
import json
import os
import re
import tempfile


# Gihon reads every base of each build, so bound the history.
HISTORY_LIMIT = 32


def build_recorded(gihon, record, products=(), jobs=None, extra_bases=(), keep_going=False, build=None):
    """Build the selected products from every known pin that can help. Return Gihon's own record.

    RECORD keeps the finished products of every build, also when it fails. The first failure stops the other
    producers, unless KEEP_GOING is set. EXTRA_BASES are more pins that the caller trusts.
    BUILD replaces gihon.build, for example with the execution of a pinned plan.
    The caller holds a lock that covers RECORD and the store.
    """
    log = record.with_name(record.name + ".checkpoints")
    absorb(log, record, gihon.store)  # A killed process leaves its log.
    bases = available_pins(gihon, record, extra_bases)
    try:
        result = (build or gihon.build)(base=bases, jobs=jobs, checkpoint_log=log, products=products,
                                        fail_fast=not keep_going, keep_going=keep_going)
    except BaseException:
        absorb(log, record, gihon.store)
        raise
    remember(record, result["digest"], result["manifest"]["artifacts"])
    log.unlink(missing_ok=True)
    return result


def available_pins(gihon, record, extra_bases=()):
    """Return trusted history pins that still have a manifest or checkpoint in this store."""
    return [pin for pin in dict.fromkeys((*pins(record), *extra_bases))
            if any((gihon.store / kind / f"{pin}.json").is_file() for kind in ("manifests", "checkpoints"))]


def checkpoints(log):
    """Read complete log events. A killed writer can leave an incomplete last line."""
    events = []
    if log.exists():
        for line in log.read_text().splitlines(keepends=True):
            if not line.endswith("\n"):
                break
            events.append(json.loads(line))
    return events


def absorb(log, record, store=None):
    """Record the full checkpoint, including reused products absent from the event log."""
    if events := checkpoints(log):
        pin = events[-1]["digest"]
        products = [event["product"] for event in events]
        if store is not None:
            path = store / "checkpoints" / f"{pin}.json"
            if path.is_file():
                products = json.loads(path.read_text())["artifacts"]
        remember(record, pin, products)
    log.unlink(missing_ok=True)


def load(record):
    history = json.loads(record.read_text()) if record.exists() else {"schema": 1, "builds": []}
    if history.get("schema") != 1:
        raise ValueError(f"Unsupported build history: {record}")
    return history


def pins(record):
    """Return the recorded pins, newest first."""
    return [build["pin"] for build in load(record)["builds"]]


def remember(record, pin, products):
    """Put PIN first. Keep earlier distinct pins, which can hold results of earlier inputs, up to HISTORY_LIMIT."""
    if not re.fullmatch(r"[0-9a-f]{64}", pin):
        raise ValueError("Gihon returned an invalid pin")
    history = load(record)
    history["builds"] = [{"pin": pin, "products": sorted(products)},
                         *(build for build in history["builds"] if build["pin"] != pin)][:HISTORY_LIMIT]
    save(record, history)


def save(path, value):
    """Replace a JSON file in one durable step."""
    temporary = None
    try:
        with tempfile.NamedTemporaryFile("w", dir=path.parent, prefix=f".{path.name}.", delete=False) as stream:
            temporary = stream.name
            json.dump(value, stream, indent=2, sort_keys=True)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        # Windows cannot rename the open temporary file or fsync a directory.
        # Request a write-through replacement after the file itself is durable.
        if os.name == "nt":
            import ctypes
            from ctypes import wintypes
            replace = ctypes.WinDLL("kernel32", use_last_error=True).MoveFileExW
            replace.argtypes = [wintypes.LPCWSTR, wintypes.LPCWSTR, wintypes.DWORD]
            replace.restype = wintypes.BOOL
            if not replace(temporary, str(path), 0x1 | 0x8):  # REPLACE_EXISTING | WRITE_THROUGH
                raise ctypes.WinError(ctypes.get_last_error())
        else:
            os.replace(temporary, path)
    except BaseException:
        if temporary is not None:
            with contextlib.suppress(FileNotFoundError):
                os.unlink(temporary)
        raise
    if os.name != "nt":
        descriptor = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)
