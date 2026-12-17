"""Check real UniFFI byte-buffer ownership and optionally measure lowering cost."""

import argparse
from array import array
import ctypes
import json
import statistics
import struct
import time

import terminal_engine_bindings as te


class LongBytes(bytes):
    def __len__(self):
        return super().__len__() + 4096


class ShortBytes(bytes):
    def __len__(self):
        return 0


def proof():
    converter = te._UniffiFfiConverterBytes
    payload = bytes(range(256)) + b"\x00\xff\x00"
    typed = array("I", [0, 0x01020304, 0xFFFFFFFF])
    cases = [
        b"",
        payload,
        bytearray(payload),
        memoryview(payload),
        memoryview(payload)[::2],
        memoryview(payload)[::-1],
        memoryview(typed),
        memoryview(typed)[::2],
        memoryview(bytearray(range(12))).cast("B", (3, 4)),
        memoryview(b"x").cast("B", ()),
        LongBytes(payload),
        ShortBytes(payload),
    ]
    for value in cases:
        expected = memoryview(value).tobytes()
        converter.check_lower(value)
        lowered = converter.lower(value)
        assert lowered.len == len(expected) + 4
        assert ctypes.string_at(lowered.data, lowered.len) == (
            len(expected).to_bytes(4, "big") + expected
        )
        # lift consumes and frees the native buffer. The result must own its bytes.
        lifted = converter.lift(lowered)
        assert lifted == expected
        assert isinstance(lifted, bytes)
        builder = te._UniffiRustBufferBuilder()
        try:
            builder.write(value)
            buffer = builder.finalize()
            try:
                assert buffer.len == len(expected)
                assert ctypes.string_at(buffer.data, buffer.len) == expected
            finally:
                buffer.free()
        finally:
            builder.discard()
    mutable = bytearray(payload)
    lowered = converter.lower(mutable)
    mutable[:] = b"x" * len(mutable)
    assert converter.lift(lowered) == payload
    for invalid in (None, "text", [1, 2, 3]):
        try:
            converter.check_lower(invalid)
        except TypeError:
            pass
        else:
            raise AssertionError("non-buffer accepted")
    # Failed scalar packing must not consume builder storage. A later write must
    # still produce an intact buffer, including when reserve grows the allocation.
    builder = te._UniffiRustBufferBuilder()
    try:
        try:
            builder.write_i8(128)
        except (OverflowError, struct.error):
            pass
        else:
            raise AssertionError("out-of-range integer accepted")
        builder.write(b"prefix")
        builder.write(payload)
        buffer = builder.finalize()
        try:
            assert ctypes.string_at(buffer.data, buffer.len) == b"prefix" + payload
        finally:
            buffer.free()
    finally:
        builder.discard()
    # All public input methods use this converter. Check a typed non-contiguous
    # buffer through send(), not only through the serialization helper.
    session = te.Session.spawn("/bin/cat", [], 80, 24, None)
    try:
        source = memoryview(array("H", [0x4141, 0x4242, 0x4343]))[::2]
        receipt = session.send(source, None)
        assert receipt.end() - receipt.start() == source.nbytes
    finally:
        session.shutdown()
    print(json.dumps({"bulk_buffer_cases": len(cases), "public_typed_send": True}))


def benchmark():
    results = []
    for size, iterations in ((0, 100), (1024, 100), (65536, 20), (1048576, 3)):
        payload = (bytes(range(256)) * ((size + 255) // 256))[:size]
        samples = []
        for _ in range(3):
            started = time.perf_counter_ns()
            for _ in range(iterations):
                lowered = te._UniffiFfiConverterBytes.lower(payload)
                lowered.free()
            samples.append((time.perf_counter_ns() - started) / iterations)
        results.append(
            {
                "bytes": size,
                "iterations": iterations,
                "median_ns": statistics.median(samples),
            }
        )
    print(json.dumps({"module": te.__file__, "lower_and_free": results}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--benchmark", action="store_true")
    parser.add_argument("--benchmark-only", action="store_true")
    options = parser.parse_args()
    if not options.benchmark_only:
        proof()
    if options.benchmark or options.benchmark_only:
        benchmark()
