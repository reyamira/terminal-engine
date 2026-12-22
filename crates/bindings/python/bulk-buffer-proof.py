"""Check C SDK byte-buffer ownership and optionally measure encoding cost."""

import argparse
from array import array
import json
import statistics
import time

import terminal_engine_bindings as te


class LongBytes(bytes):
    def __len__(self):
        return super().__len__() + 4096


class ShortBytes(bytes):
    def __len__(self):
        return 0


def proof():
    def encode(value):
        writer = te._Writer()
        writer.write("Vec<u8>", value)
        return writer.data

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
        lowered = encode(value)
        assert lowered == len(expected).to_bytes(4, "little") + expected
        lifted = te._Reader(memoryview(lowered)).decode("Vec<u8>")
        lowered[:] = b"x" * len(lowered)
        assert isinstance(lifted, bytes) and lifted == expected
    mutable = bytearray(payload)
    lowered = encode(mutable)
    mutable[:] = b"x" * len(mutable)
    assert te._Reader(memoryview(lowered)).decode("Vec<u8>") == payload
    for invalid in (None, "text", [1, 2, 3]):
        try:
            encode(invalid)
        except TypeError:
            pass
        else:
            raise AssertionError("non-buffer accepted")
    # A failed scalar write must leave previous fields and the next blob intact.
    writer = te._Writer()
    writer.write("u8", 42)
    try:
        writer.write("i8", 128)
    except ValueError:
        pass
    else:
        raise AssertionError("out-of-range integer accepted")
    writer.write("Vec<u8>", payload)
    assert writer.data == b"*" + len(payload).to_bytes(4, "little") + payload

    # Exercise the real C input and borrowed event buffers. Keep the bytes until
    # after shutdown, when the native event storage is no longer accessible.
    output = []

    class Listener(te.EventListener):
        def on_event(self, sequence, event):
            if isinstance(event, te.Event.OUTPUT):
                output.append(event.bytes)

    session = te.Session.spawn("/bin/cat", [], 80, 24, Listener())
    try:
        source = memoryview(array("H", [0x4141, 0x4242, 0x4343]))[::2]
        receipt = session.send(source, None)
        assert receipt.end() - receipt.start() == source.nbytes
        session.send(b"\r", None)
        session.wait_text("AACC", 3000).result()
    finally:
        session.shutdown()
    assert output and all(isinstance(chunk, bytes) for chunk in output)
    assert b"AACC" in b"".join(output)
    print(json.dumps({"bulk_buffer_cases": len(cases), "public_typed_send": True}))


def benchmark():
    results = []
    for size, iterations in ((0, 100), (1024, 100), (65536, 20), (1048576, 3)):
        payload = (bytes(range(256)) * ((size + 255) // 256))[:size]
        samples = []
        for _ in range(3):
            started = time.perf_counter_ns()
            for _ in range(iterations):
                te._Writer().write("Vec<u8>", payload)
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
