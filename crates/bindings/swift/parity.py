"""Compile every installed schema declaration through the public Swift package."""

import argparse
import json
from pathlib import Path


SCALARS = {
    "()": "Void", "bool": "Bool", "f32": "Float", "f64": "Double",
    "Vec<u8>": "Data", "HashMap<String,String>": "[String: String]",
    **{f"{prefix}{bits}": f"{name}{bits}"
       for prefix, name in (("i", "Int"), ("u", "UInt"))
       for bits in (8, 16, 32, 64)},
}


def swift_type(name):
    if name in SCALARS:
        return SCALARS[name]
    if name.startswith("Option<"):
        return swift_type(name[7:-1]) + "?"
    if name.startswith("Vec<"):
        return "[" + swift_type(name[4:-1]) + "]"
    return name


def identifier(name):
    parts = name.split("_")
    value = parts[0][:1].lower() + parts[0][1:] + "".join(p.capitalize() for p in parts[1:])
    return "`" + value + "`"


def declarations(schema):
    yield "import Foundation\nimport TerminalEngine\n"
    for index, (name, definition) in enumerate(schema["types"].items()):
        yield f"private func type{index}(_ value: {name}) {{"
        yield f"    let _: {name}.Type = {name}.self"
        if definition["kind"] == "record":
            fields = definition["fields"]
            args = ", ".join(f'{identifier(f["name"])}: value.{identifier(f["name"])}' for f in fields)
            yield f"    let _: {name} = {name}({args})"
            for field in fields:
                yield f'    let _: {swift_type(field["type"])} = value.{identifier(field["name"])}'
        elif definition["kind"] in ("enum", "error"):
            yield "    switch value {"
            for variant in definition["variants"]:
                case = variant["name"] if definition["kind"] == "error" else identifier(variant["name"])
                yield f"    case .{case}: break"
            yield "    }"
        elif definition["kind"] != "object":
            raise ValueError(f"Unsupported schema type: {name}")
        yield "}"
        if definition["kind"] in ("enum", "error"):
            for tag, variant in enumerate(definition["variants"]):
                fields = variant["fields"]
                params = ", ".join(f'_ v{i}: {swift_type(f["type"])}' for i, f in enumerate(fields))
                args = ", ".join(f'v{i}' if variant.get("tuple") else f'{identifier(f["name"])}: v{i}'
                                 for i, f in enumerate(fields))
                case = variant["name"] if definition["kind"] == "error" else identifier(variant["name"])
                payload = f"({args})" if fields else ""
                yield f"private func variant{index}_{tag}({params}) -> {name} {{ .{case}{payload} }}"
    for index, method in enumerate(schema["methods"]):
        params = []
        target = ""
        if method["owner"]:
            if method["static"]:
                target = method["owner"] + "."
            else:
                params.append(f'_ receiver: {method["owner"]}')
                target = "receiver."
        for i, field in enumerate(method["args"]):
            params.append(f'_ a{i}: {swift_type(field["type"])}')
        args = ", ".join(f'{identifier(f["name"])}: a{i}' for i, f in enumerate(method["args"]))
        throwing = " throws" if method["error"] else ""
        attempt = "try " if method["error"] else ""
        result = swift_type(method["return"])
        yield f'private func method{index}({", ".join(params)}){throwing} -> {result} {{'
        yield f'    return {attempt}{target}{identifier(method["name"])}({args})'
        yield "}"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("schema", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    schema = json.loads(args.schema.read_text())
    if schema["features"] != ["local", "remote", "device", "directory"]:
        raise ValueError("Swift proof requires all four SDK features")
    keys = [(m["owner"], m["name"]) for m in schema["methods"]]
    if len(keys) != len(set(keys)):
        raise ValueError("Duplicate schema method")
    args.output.write_text("\n".join(declarations(schema)) + "\n")
    print(f'Swift API parity: compiling {len(schema["types"])} types and {len(schema["methods"])} methods')


if __name__ == "__main__":
    main()
