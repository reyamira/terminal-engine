"""Generate C wire layouts for every type and method in an installed SDK schema."""
import json
from pathlib import Path
import sys

SIZES = {"u8": 1, "i8": 1, "u16": 2, "i16": 2, "u32": 4, "i32": 4, "f32": 4, "u64": 8, "i64": 8, "f64": 8}
LISTENER = "Option<EventListener>"


def walk(types, expr):
    """Return C statements that validate and consume one encoded value."""
    if expr == "()":
        return ""
    if expr in SIZES:
        return f"sdk_advance(r, {SIZES[expr]});"
    if expr == "bool":
        return "(void)sdk_flag(r);"
    if expr in ("String", "Vec<u8>"):
        return "sdk_blob(r);"
    if expr.startswith("Option<"):
        return f"if (sdk_flag(r)) {{ {walk(types, expr[7:-1])} }}"
    if expr.startswith("Vec<"):
        return f"for (uint64_t n = sdk_number(r, 4); n; --n) {{ {walk(types, expr[4:-1])} }}"
    if expr.startswith("HashMap<"):
        items = " ".join(walk(types, item) for item in expr[8:-1].split(","))
        return f"for (uint64_t n = sdk_number(r, 4); n; --n) {{ {items} }}"
    if types[expr]["kind"] == "object":
        return "sdk_handle(r);"
    return f"sdk_walk_{expr}(r);"


def fields(types, group):
    return " ".join(walk(types, field["type"]) for field in group["fields"])


def header(types):
    yield "/* Generated from the installed SDK schema. */"
    yield "#ifndef SDK_SCHEMA_H\n#define SDK_SCHEMA_H\n#include \"wire.h\""
    for name, item in types.items():
        if item["kind"] == "object":
            continue
        yield f"void sdk_walk_{name}(sdk_reader *r);"
        if "variants" in item:
            tags = ", ".join(f"SDK_{name}_{v['name']} = {i}" for i, v in enumerate(item["variants"]))
            yield f"enum {{ {tags} }};"
    yield "#endif"


def source(schema):
    types, methods = schema["types"], schema["methods"]
    yield "/* Generated from the installed SDK schema. */"
    yield "#include \"sdk-schema.h\""
    for name, item in types.items():
        if item["kind"] == "object":
            continue
        yield f"void sdk_walk_{name}(sdk_reader *r) {{"
        if "variants" in item:
            yield "  switch (sdk_number(r, 4)) {"
            for tag, variant in enumerate(item["variants"]):
                yield f"  case {tag}: {fields(types, variant)} break;"
            yield f"  default: sdk_fail(\"invalid {name} tag\");"
            yield "  }"
        else:
            yield f"  (void)r; {fields(types, item)}"
        yield "}"
    table = []
    for index, method in enumerate(methods):
        owner = method["owner"]
        name = f"{owner}.{method['name']}" if owner else method["name"]
        inputs = [] if method["static"] else [owner]
        inputs += [arg["type"] for arg in method["args"] if arg["type"] != LISTENER]
        arguments = " ".join(walk(types, item) for item in inputs)
        yield f"static void args_{index}(sdk_reader *r) {{ (void)r; {arguments} }}"
        yield f"static void result_{index}(sdk_reader *r) {{ (void)r; {walk(types, method['return'])} }}"
        error = f"sdk_walk_{method['error']}" if method["error"] else "NULL"
        listener = any(arg["type"] == LISTENER for arg in method["args"])
        table.append(
            f"  {{\"{name}\", \"{method['feature']}\", args_{index}, result_{index}, {error}, "
            f"{int(bool(inputs))}, {int(listener)}, 0}},"
        )
    yield "sdk_method sdk_methods[] = {"
    yield from table
    yield "};"
    yield f"const size_t sdk_method_count = {len(methods)};"
    yield f"const size_t sdk_type_count = {len(types)};"


def main():
    if len(sys.argv) != 3:
        sys.exit("usage: python3 generate.py SCHEMA_JSON OUTPUT_DIR")
    schema = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
    output = Path(sys.argv[2])
    for name, lines in (("sdk-schema.h", header(schema["types"])), ("sdk-schema.c", source(schema))):
        (output / name).write_text("\n".join(lines) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
