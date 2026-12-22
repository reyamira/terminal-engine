"""Emit a bounded rejection corpus from the library's real wire schema.

Only structurally invalid arguments or unknown object IDs reach the library.
No corpus entry can start a process, access a file, or connect to a service.
"""
import argparse
import json
from itertools import chain
import re
from pathlib import Path

SIZES = {"u8": 1, "i8": 1, "u16": 2, "i16": 2, "u32": 4,
         "i32": 4, "f32": 4, "u64": 8, "i64": 8, "f64": 8}
LIMIT = 2048
LISTENER = "Option<EventListener>"


class Rng:
    def __init__(self, seed):
        self.state = seed

    def next(self):
        self.state = (self.state * 6364136223846793005 + 1442695040888963407) & ((1 << 64) - 1)
        return self.state ^ (self.state >> 29)


def number(value, width=4):
    return value.to_bytes(width, "little")


def minimum(types, expr):
    if expr == "()":
        return 0
    if expr in SIZES:
        return SIZES[expr]
    if expr == "bool" or expr.startswith("Option<"):
        return 1
    if expr == "String" or expr.startswith(("Vec<", "HashMap<")):
        return 4
    item = types[expr]
    if item["kind"] == "object":
        return 8
    if "variants" in item:
        return 4 + min(sum(minimum(types, field["type"]) for field in variant["fields"])
                       for variant in item["variants"])
    return sum(minimum(types, field["type"]) for field in item["fields"])


def sample(types, expr, rng, populated):
    """Generate small, structurally valid values; object IDs always remain zero."""
    if expr == "()":
        return b""
    if expr in SIZES:
        return number(rng.next() & ((1 << (8 * SIZES[expr])) - 1), SIZES[expr])
    if expr == "bool":
        return bytes([rng.next() & 1])
    if expr == "String":
        value = ("decoder-\u03bb\U0001f642" if populated else "").encode()
        return number(len(value)) + value
    if expr.startswith("Option<"):
        return b"\1" + sample(types, expr[7:-1], rng, populated) if populated else b"\0"
    if expr.startswith("Vec<"):
        if minimum(types, expr[4:-1]) == 0:
            raise ValueError("zero-width vector elements are outside the bounded oracle")
        count = 2 if populated else 0
        return number(count) + b"".join(sample(types, expr[4:-1], rng, populated) for _ in range(count))
    if expr == "HashMap<String,String>":
        return number(1) + number(1) + b"k" + number(1) + b"v" if populated else number(0)
    item = types[expr]
    if item["kind"] == "object":
        return number(0, 8)
    if "variants" in item:
        tag = rng.next() % len(item["variants"]) if populated else 0
        return number(tag) + b"".join(sample(types, field["type"], rng, populated)
                                     for field in item["variants"][tag]["fields"])
    return b"".join(sample(types, field["type"], rng, populated) for field in item["fields"])


class Rejected(Exception):
    pass


class Reader:
    """Independent wire validator, not an engine or SDK operation dispatcher."""
    def __init__(self, data):
        self.data = data
        self.at = 0

    def take(self, size):
        end = self.at + size
        if end > len(self.data):
            raise Rejected
        result = self.data[self.at:end]
        self.at = end
        return result

    def count(self):
        return int.from_bytes(self.take(4), "little")

    def walk(self, types, expr):
        if expr == "()":
            return None
        if expr in SIZES:
            return self.take(SIZES[expr])
        if expr == "bool":
            tag = self.take(1)[0]
            if tag > 1:
                raise Rejected
            return tag
        if expr == "String":
            try:
                return self.take(self.count()).decode("utf-8")
            except UnicodeDecodeError:
                raise Rejected from None
        if expr.startswith("Option<"):
            return self.walk(types, expr[7:-1]) if self.walk(types, "bool") else None
        if expr.startswith("Vec<"):
            count = self.count()
            # Every exposed vector element consumes at least one wire byte.
            if count > len(self.data) - self.at:
                raise Rejected
            for _ in range(count):
                self.walk(types, expr[4:-1])
            return None
        if expr == "HashMap<String,String>":
            count = self.count()
            if count > (len(self.data) - self.at) // 8:
                raise Rejected
            keys = set()
            for _ in range(count):
                key = self.walk(types, "String")
                self.walk(types, "String")
                if key in keys:
                    raise Rejected
                keys.add(key)
            return None
        item = types[expr]
        if item["kind"] == "object":
            # The corpus runs before any object creation, so every ID is invalid.
            self.take(8)
            raise Rejected
        fields = item.get("fields")
        if fields is None:
            tag = self.count()
            if tag >= len(item["variants"]):
                raise Rejected
            fields = item["variants"][tag]["fields"]
        for field in fields:
            self.walk(types, field["type"])
        return None


def rejected(types, inputs, data):
    reader = Reader(data)
    try:
        for expr in inputs:
            reader.walk(types, expr)
        return reader.at != len(data)
    except Rejected:
        return True


def mutations(base, rng, rounds):
    # All prefixes exercise exact truncation boundaries, including UTF-8 interiors.
    yield from (base[:end] for end in range(len(base)))
    yield base + b"\0"
    for _ in range(rounds):
        value = bytearray(base)
        op = rng.next() % 6
        at = rng.next() % (len(value) + 1)
        if op == 0:
            value = value[:at]
        elif op == 1 and value:
            value[at % len(value)] ^= 1 << (rng.next() % 8)
        elif op == 2:
            value[at:at] = number(rng.next() & 0xffffffff)
        elif op == 3 and value:
            value[at:min(at + 4, len(value))] = b"\xff" * min(4, len(value) - at)
        elif op == 4:
            value += bytes([rng.next() & 255])
        else:
            value = bytearray((rng.next() >> 32) & 255 for _ in range(rng.next() % 97))
        if len(value) <= LIMIT:
            yield bytes(value)


def bounded(value, maximum):
    result = int(value, 0)
    if not 0 <= result <= maximum:
        raise argparse.ArgumentTypeError(f"expected an integer from 0 through {maximum}")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("schema", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--seed", type=lambda s: bounded(s, (1 << 64) - 1), default=0x54454445434f4445)
    parser.add_argument("--rounds", type=lambda s: bounded(s, 512), default=32)
    args = parser.parse_args()
    schema = json.loads(args.schema.read_text(encoding="utf-8"))
    types = schema["types"]
    rng = Rng(args.seed)
    cases = []
    for method in schema["methods"]:
        name = f"{method['owner']}.{method['name']}" if method["owner"] else method["name"]
        if not re.fullmatch(r"[A-Za-z_][A-Za-z_0-9]*(\.[A-Za-z_][A-Za-z_0-9]*)?", name):
            raise ValueError("invalid schema method name")
        inputs = ([] if method["static"] else [method["owner"]]) + [
            arg["type"] for arg in method["args"] if arg["type"] != LISTENER]
        seen = set()
        for populated in (False, True):
            base = b"".join(sample(types, expr, rng, populated) for expr in inputs)
            if len(base) > LIMIT:
                raise ValueError(f"sample exceeds {LIMIT} bytes: {name}")
            # Complete invalid-receiver seeds reach the handle check as well.
            for candidate in chain((base,), mutations(base, rng, args.rounds)):
                if candidate not in seen and rejected(types, inputs, candidate):
                    seen.add(candidate)
                    cases.append((name, candidate))
                    if len(cases) > 65536:
                        raise ValueError("corpus exceeds 65536 cases")
        if not seen:
            raise ValueError(f"no rejecting cases for {name}")
    with args.output.open("w", encoding="utf-8") as out:
        out.write("/* Generated rejection-only corpus. Do not edit. */\n")
        out.write(f"#define CORPUS_SEED UINT64_C({args.seed})\n#define CORPUS_ROUNDS {args.rounds}\n")
        out.write(f"#define CORPUS_METHODS {len(schema['methods'])}\n")
        out.write("static const struct corpus_case { const char *method; const uint8_t *data; size_t len; } corpus[] = {\n")
        for name, data in cases:
            octets = ",".join(str(byte) for byte in data) or "0"
            out.write(f"  {{{json.dumps(name)}, (const uint8_t[]){{{octets}}}, {len(data)}}},\n")
        out.write("};\n")


if __name__ == "__main__":
    main()
