"""Standard library ctypes consumer of the C ABI in terminal-engine-interop.h.

Usage: python3 python-proof.py /absolute/path/to/libterminal_engine_interop.so.1

This is an example, not a supported Python package. It runs one real local PTY
session with a Python child process.
"""

import ctypes
import os
import sys
from contextlib import contextmanager
from ctypes import POINTER, byref, c_char_p, c_int32, c_size_t, c_uint8, c_uint32, c_uint64, c_void_p
from dataclasses import dataclass

ABI_VERSION = 0x00010001
OK, TIMED_OUT, CANCELLED = 0, 3, 6


class Buffer(ctypes.Structure):
    _fields_ = [("data", c_void_p), ("len", c_size_t)]


class CObservation(ctypes.Structure):
    _fields_ = [
        ("text", Buffer),
        ("revision", c_uint64),
        ("columns", c_uint32),
        ("rows", c_uint32),
        ("alive", c_uint8),
        ("output_drained", c_uint8),
        ("has_exit_code", c_uint8),
        ("exit_code", c_int32),
    ]


@dataclass(frozen=True)
class Observation:
    text: str
    revision: int
    columns: int
    rows: int
    alive: bool
    output_drained: bool
    exit_code: int | None


class InteropError(Exception):
    def __init__(self, status, detail):
        super().__init__(f"terminal engine status {status}: {detail}")
        self.status = status


def load_library(path):
    """Load the library and check its ABI before touching any other symbol."""
    library = ctypes.CDLL(path)
    abi_version = library.te_interop_abi_version
    abi_version.argtypes, abi_version.restype = [], c_uint32
    runtime = abi_version()
    if runtime >> 16 != ABI_VERSION >> 16 or runtime < ABI_VERSION:
        raise RuntimeError(f"incompatible ABI: client {ABI_VERSION:#010x}, library {runtime:#010x}")

    # Each of these functions also takes a trailing error buffer and returns a status.
    observation = POINTER(CObservation)
    handle_out = POINTER(c_void_p)
    signatures = {
        "spawn": [c_char_p, POINTER(c_char_p), c_size_t, c_uint32, c_uint32, handle_out],
        "send": [c_void_p, c_char_p, c_size_t, POINTER(c_uint64), POINTER(c_uint64)],
        "resize": [c_void_p, c_uint32, c_uint32],
        "observe": [c_void_p, observation],
        "wait_text": [c_void_p, c_char_p, c_uint32, observation],
        "wait_exit": [c_void_p, c_uint32, observation],
        "wait_exit_start": [c_void_p, c_uint32, handle_out],
        "wait_result": [c_void_p, observation],
        "wait_cancel": [c_void_p],
        "wait_free": [c_void_p],
        "session_free": [c_void_p],
    }
    for name, argument_types in signatures.items():
        function = getattr(library, f"te_interop_{name}")
        function.argtypes = [*argument_types, POINTER(Buffer)]
        function.restype = c_uint32
    library.te_interop_buffer_free.argtypes = [Buffer]
    library.te_interop_buffer_free.restype = None
    return library


def take_text(library, buffer):
    """Copy a library-owned UTF-8 buffer into a str, then release it."""
    try:
        return ctypes.string_at(buffer.data, buffer.len).decode() if buffer.len else ""
    finally:
        library.te_interop_buffer_free(buffer)


def call(library, name, *arguments):
    error = Buffer()
    status = getattr(library, f"te_interop_{name}")(*arguments, byref(error))
    detail = take_text(library, error)
    if status != OK:
        raise InteropError(status, detail)


def observe(library, name, *arguments):
    """Call any function that returns an observation."""
    raw = CObservation()
    call(library, name, *arguments, byref(raw))
    return Observation(
        text=take_text(library, raw.text),
        revision=raw.revision,
        columns=raw.columns,
        rows=raw.rows,
        alive=bool(raw.alive),
        output_drained=bool(raw.output_drained),
        exit_code=raw.exit_code if raw.has_exit_code else None,
    )


def c_string(value):
    encoded = value.encode()
    if b"\0" in encoded:
        raise ValueError("C strings cannot contain NUL")
    return encoded


def send(library, session, data):
    """Send bytes, which can contain NUL. Return the admitted byte range."""
    start, end = c_uint64(), c_uint64()
    call(library, "send", session, data, len(data), byref(start), byref(end))
    return range(start.value, end.value)


@contextmanager
def spawn(library, program, arguments, columns, rows):
    session = c_void_p()
    argv = (c_char_p * len(arguments))(*map(c_string, arguments))
    call(library, "spawn", c_string(program), argv, len(arguments), columns, rows, byref(session))
    try:
        yield session
    finally:
        # Freeing also shuts the session down.
        call(library, "session_free", session)


@contextmanager
def exit_wait(library, session, timeout_ms):
    """A cancellable wait. Another thread can cancel it while wait_result blocks."""
    wait = c_void_p()
    call(library, "wait_exit_start", session, timeout_ms, byref(wait))
    try:
        yield wait
    finally:
        call(library, "wait_free", wait)


@contextmanager
def fails_with(status):
    try:
        yield
    except InteropError as error:
        if error.status != status:
            raise
    else:
        raise RuntimeError(f"expected terminal engine status {status}")


def require(condition, description):
    if not condition:
        raise RuntimeError(f"proof failed: {description}")


# Raw mode delivers every input byte, including NUL, to the child unchanged.
# It also disables newline translation, so output uses explicit CR LF.
CHILD = r"""
import os, sys, tty
tty.setraw(0)
sys.stdout.buffer.write(b"READY\r\n")
sys.stdout.flush()
line = sys.stdin.buffer.readline()
size = os.get_terminal_size(0)
sys.stdout.buffer.write(b"filler\r\n" * 200)
report = f"GOT:{line.decode()!r}\r\nSIZE:{size.columns}x{size.lines}\r\nEND\r\n"
sys.stdout.buffer.write(report.encode())
sys.exit(7)
"""


def run_proof(library):
    with spawn(library, sys.executable, ["-c", CHILD], 80, 24) as session:
        observe(library, "wait_text", session, c_string("READY"), 5000)

        with fails_with(TIMED_OUT):
            observe(library, "wait_text", session, c_string("unreachable"), 50)

        with exit_wait(library, session, 5000) as wait:
            call(library, "wait_cancel", wait)
            with fails_with(CANCELLED):
                observe(library, "wait_result", wait)

        # The session stays usable after a timeout and a cancellation.
        call(library, "resize", session, 100, 31)
        current = observe(library, "observe", session)
        require(current.alive and current.exit_code is None, "child is still running")
        require((current.columns, current.rows) == (100, 31), "observation reports the new size")

        payload = "native-\u03bb\0end\n".encode()
        require(len(send(library, session, payload)) == len(payload), "all input bytes admitted")

        final = observe(library, "wait_exit", session, 5000)
        require(final.exit_code == 7 and not final.alive, "child exit code")
        require(final.output_drained and "END" in final.text, "final output drained")
        require(f"GOT:{payload.decode()!r}" in final.text, "UTF-8 and NUL roundtrip")
        require("SIZE:100x31" in final.text, "child sees the new size")


def main():
    if len(sys.argv) != 2 or not os.path.isabs(sys.argv[1]):
        sys.exit(f"usage: python3 {sys.argv[0]} /absolute/path/to/libterminal_engine_interop.so.1")
    run_proof(load_library(sys.argv[1]))
    print(
        "Python consumer: real PTY, UTF-8, embedded NUL, resize, observation, timeout, "
        "cancellation, exit and output drainage passed"
    )


if __name__ == "__main__":
    main()
