"""Generate the Swift package sources for one native SDK feature set."""

import argparse
from collections import defaultdict
from functools import cache
import json
from pathlib import Path
import shutil
from textwrap import indent


HERE = Path(__file__).resolve().parent
SWIFT = {
    "bool": "Bool", "f32": "Float", "f64": "Double", "()": "Void",
    "Vec<u8>": "Data", "HashMap<String,String>": "[String: String]",
    **{f"{prefix}{bits}": f"{name}{bits}"
       for prefix, name in (("i", "Int"), ("u", "UInt"))
       for bits in (8, 16, 32, 64)},
}


def swift_type(name):
    if name in SWIFT:
        return SWIFT[name]
    if name.startswith("Option<"):
        return swift_type(name[7:-1]) + "?"
    if name.startswith("Vec<"):
        return f"[{swift_type(name[4:-1])}]"
    return name


def camel(name):
    head, *tail = name.split("_")
    return head[:1].lower() + head[1:] + "".join(word.capitalize() for word in tail)


def identifier(name):
    value = camel(name)
    return f"`{value}`" if value in {"guard", "protocol", "repeat"} else value


def parameter(field):
    declaration = f'{identifier(field["name"])}: {swift_type(field["type"])}'
    if "default" in field:
        value = field["default"]
        declaration += " = " + ("nil" if value is None else json.dumps(value))
    return declaration


def handle_check(types):
    # A containing value also borrows its objects when passed to a method.
    @cache
    def contains(name):
        if name.startswith(("Option<", "Vec<")):
            return contains(name.split("<", 1)[1][:-1])
        if name not in types:
            return False
        definition = types[name]
        if definition["kind"] == "object":
            return True
        return any(contains(field["type"])
                   for part in definition.get("variants", [definition])
                   for field in part["fields"])

    return contains


def record(name, definition, protocols):
    fields = definition["fields"]
    yield f"public struct {name}: {protocols} {{"
    for field in fields:
        yield f'    public var {identifier(field["name"])}: {swift_type(field["type"])}'
    yield ""
    yield f'    public init({", ".join(map(parameter, fields))}) {{'
    for field in fields:
        key = identifier(field["name"])
        yield f"        self.{key} = {key}"
    yield "    }"
    yield ""
    yield "    fileprivate static func sdkRead(_ input: inout SDKReader) throws -> Self {"
    yield "        try Self("
    yield ",\n".join(f'            {camel(f["name"])}: input.value()' for f in fields)
    yield "        )"
    yield "    }"
    yield ""
    yield "    fileprivate func sdkWrite(_ output: inout SDKWriter) throws {"
    for field in fields:
        yield f'        try output.append(self.{identifier(field["name"])})'
    yield "    }"
    yield "}"


def payload(variant, *, reading=False):
    if not variant["fields"]:
        return ""
    parts = []
    for field in variant["fields"]:
        label = camel(field["name"]) if reading else identifier(field["name"])
        value = "input.value()" if reading else swift_type(field["type"])
        parts.append(value if variant.get("tuple") else f"{label}: {value}")
    return "(" + ", ".join(parts) + ")"


def enumeration(name, definition, protocols):
    error = definition["kind"] == "error"
    raw = definition.get("repr")
    cases = [(v["name"] if error else identifier(v["name"]), v) for v in definition["variants"]]
    if error:
        protocols = "LocalizedError, " + protocols
    if raw:
        protocols = swift_type(raw) + ", " + protocols
    yield f"public enum {name}: {protocols} {{"
    for tag, (case, variant) in enumerate(cases):
        suffix = f" = {tag}" if raw else payload(variant)
        yield f"    case {case}{suffix}"
    if error:
        yield ""
        yield "    public var errorDescription: String? { String(reflecting: self) }"
    yield ""
    yield "    fileprivate static func sdkRead(_ input: inout SDKReader) throws -> Self {"
    yield "        let tag = try input.integer(UInt32.self)"
    invalid = f'throw TerminalEngineRuntimeError("Invalid {name} tag: \\(tag)")'
    if raw:
        yield f"        guard let raw = {swift_type(raw)}(exactly: tag), let value = Self(rawValue: raw) else {{"
        yield f"            {invalid}"
        yield "        }"
        yield "        return value"
    else:
        yield "        switch tag {"
        for tag, (case, variant) in enumerate(cases):
            prefix = "try " if variant["fields"] else ""
            yield f"        case {tag}: return {prefix}.{case}{payload(variant, reading=True)}"
        yield f"        default: {invalid}"
        yield "        }"
    yield "    }"
    yield ""
    yield "    fileprivate func sdkWrite(_ output: inout SDKWriter) throws {"
    if raw:
        yield "        output.integer(UInt32(rawValue))"
    else:
        yield "        switch self {"
        for tag, (case, variant) in enumerate(cases):
            fields = [f"v{i}" for i in range(len(variant["fields"]))]
            match = f'let .{case}({", ".join(fields)})' if fields else f".{case}"
            yield f"        case {match}:"
            yield f"            output.integer(UInt32({tag}))"
            for field in fields:
                yield f"            try output.append({field})"
        yield "        }"
    yield "    }"
    yield "}"


def signature(method):
    arguments = ", ".join(map(parameter, method["args"]))
    result = f'func {identifier(method["name"])}({arguments})'
    if method["error"]:
        result += " throws"
    if method["return"] != "()":
        result += " -> " + swift_type(method["return"])
    return result


def method_body(method, contains_handle):
    owner, name = method["owner"], method["name"]
    access = "public" if not owner else "public static" if method["static"] else "open"
    yield f"{access} {signature(method)} {{"
    values = [] if method["static"] else ["self"]
    owners = values.copy()
    listener = None
    for argument in method["args"]:
        key = identifier(argument["name"])
        if argument["type"] == "Option<EventListener>":
            listener = key
        else:
            values.append(key)
            if contains_handle(argument["type"]):
                owners.append(key)
    path = f"{owner}.{name}" if owner else name
    keep = owners[0] if len(owners) == 1 else f'({", ".join(owners)})'
    options = [f'"{path}"', f"keeping: {keep}"]
    if listener:
        options.append(f"listener: {listener}")
    if method["error"]:
        options.append(f'failure: {method["error"]}.sdkRead')
    options.append("read: { _ in }" if method["return"] == "()" else "read: { try $0.value() }")
    attempt = "try" if method["error"] else "try!"
    call = f'    return {attempt} sdkCall({", ".join(options)})'
    if values:
        yield call + " { buffer in"
        for value in values:
            yield f"        try buffer.append({value})"
        yield "    }"
    else:
        yield call
    yield "}"


def object_type(name, methods, contains_handle):
    yield f"public protocol {name}Protocol: AnyObject, Sendable {{"
    for method in methods:
        if not method["static"]:
            yield "    " + signature(method)
    yield "}"
    yield ""
    yield f"open class {name}: {name}Protocol, @unchecked Sendable, SDKObject {{"
    yield "    fileprivate let sdkHandle: UInt64"
    yield ""
    yield "    /// Takes ownership of one native handle. Do not pass a borrowed handle."
    yield "    public required init(unsafeFromHandle handle: UInt64) { sdkHandle = handle }"
    yield "    public struct NoHandle { public init() {} }"
    yield "    public init(noHandle: NoHandle) { sdkHandle = 0 }"
    yield "    deinit { releaseHandle() }"
    for method in methods:
        yield ""
        yield indent("\n".join(method_body(method, contains_handle)), "    ")
    yield "}"


def sources(schema):
    yield (HERE / "runtime.swift").read_text(encoding="utf-8").rstrip()
    expected = json.dumps(schema, separators=(",", ":"), ensure_ascii=False)
    delimiter = "#"
    while '"' + delimiter in expected or "\\" + delimiter in expected:
        delimiter += "#"
    yield f'private let sdkExpectedSchema = {delimiter}"{expected}"{delimiter}'
    types = schema["types"]
    contains_handle = handle_check(types)
    methods = defaultdict(list)
    for method in schema["methods"]:
        methods[method["owner"]].append(method)
    for name, definition in types.items():
        if definition["kind"] == "object":
            yield "\n".join(object_type(name, methods[name], contains_handle))
        else:
            protocols = "Sendable, SDKValue"
            if not contains_handle(name):
                protocols = "Hashable, " + protocols
            generate = record if definition["kind"] == "record" else enumeration
            yield "\n".join(generate(name, definition, protocols))
    for method in methods[None]:
        yield "\n".join(method_body(method, contains_handle))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("schema", type=Path)
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    schema = json.loads(args.schema.read_text(encoding="utf-8"))
    output = args.destination
    output.mkdir(parents=True, exist_ok=True)
    (output / "terminal_engine_bindings.swift").write_text(
        "\n\n".join(sources(schema)) + "\n", encoding="utf-8"
    )
    shutil.copyfile(HERE.parents[1] / "c/terminal-engine-interop.h", output / "terminal_engine_bindingsFFI.h")
    (output / "terminal_engine_bindingsFFI.modulemap").write_text(
        'module terminal_engine_bindingsFFI {\n    header "terminal_engine_bindingsFFI.h"\n    export *\n}\n',
        encoding="utf-8",
    )


if __name__ == "__main__":
    main()
