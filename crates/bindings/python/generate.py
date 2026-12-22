"""Generate a standalone, typed Python API for the Terminal Engine C SDK."""

import argparse
import hashlib
import json
from pathlib import Path
import re


PRIMITIVES = {
    "()": "None", "bool": "bool", "String": "str", "Vec<u8>": "bytes",
    "HashMap<String,String>": "dict[str, str]", "f32": "float", "f64": "float",
    **{f"{sign}{width}": "int" for sign in "iu" for width in (8, 16, 32, 64)},
}


def annotation(name):
    if name in PRIMITIVES:
        return PRIMITIVES[name]
    if name.startswith("Option<"):
        return annotation(name[7:-1]) + " | None"
    if name.startswith("Vec<"):
        return f"list[{annotation(name[4:-1])}]"
    return name


def field_declaration(field):
    default = f" = {field['default']!r}" if "default" in field else ""
    return f"{field['name']}: {annotation(field['type'])}{default}"


def constant(name):
    return re.sub(r"(?<=[a-z0-9])(?=[A-Z])", "_", name).upper()


def emit_enum(name, spec):
    variants = spec["variants"]
    error = spec["kind"] == "error"
    if not error and not any(v["fields"] for v in variants):
        yield f"class {name}(_Enum):"
        for index, variant in enumerate(variants):
            yield f"    {constant(variant['name'])} = {index}"
        return

    base = "_TypedError" if error else "_Variant"
    yield f"class {name}({base}):"
    yield "    _variants = []"
    if not error:
        for variant in variants:
            member = constant(variant["name"])
            yield ""
            yield f"    def is_{member}(self) -> bool:"
            yield f"        return isinstance(self, {name}.{member})"
            yield f"    is_{member.lower()} = is_{member}"
    for variant in variants:
        member = variant["name"] if error else constant(variant["name"])
        subtype = f"_{name}{variant['name']}"
        yield "\n"
        yield "@_dataclass"
        yield f"class {subtype}({name}):"
        if not variant["fields"]:
            yield "    pass"
        for field in variant["fields"]:
            yield "    " + field_declaration(field)
        if variant.get("tuple"):
            fields = ", ".join(f"self.{field['name']}" for field in variant["fields"])
            yield ""
            yield "    def __getitem__(self, index):"
            yield f"        return ({fields},)[index]"
        yield ""
        yield f"{name}.{member} = _variant({name}, {member!r}, {subtype})"


def method_key(method):
    owner = method["owner"]
    return (owner + "." if owner else "") + method["name"]


def emit_method(method, protocol=False):
    owner, name = method["owner"], method["name"]
    indent = "    " if owner else ""
    params = []
    args = []
    if owner:
        if method["static"]:
            yield "    @classmethod"
            params.append("cls")
        else:
            params.append("self")
            args.append("self")
    for arg in method["args"]:
        params.append(field_declaration(arg))
        args.append(arg["name"])
    result = annotation(method["return"])
    signature = f"{indent}def {name}({', '.join(params)}) -> {result}:"
    if protocol:
        yield signature + " ..."
        return
    yield signature
    call = ", ".join([repr(method_key(method).encode("ascii")), *args])
    yield f"{indent}    return _call({call})"


def generate(schema):
    yield Path(__file__).with_name("native.py").read_text().rstrip()
    encoded = json.dumps(schema, sort_keys=True, separators=(",", ":")).encode()
    yield "\n"
    yield "_types, _methods = _load_schema("
    yield f"    {hashlib.sha256(encoded).hexdigest()!r}, {schema['features']!r},"
    for names in (schema["types"], map(method_key, schema["methods"])):
        yield "    ("
        for name in names:
            yield f"        {name!r},"
        yield "    ),"
    yield ")"
    exports = ["InternalError", "EventListener"]
    methods = {}
    for method in schema["methods"]:
        methods.setdefault(method["owner"], []).append(method)
    for name, spec in schema["types"].items():
        exports.append(name)
        yield "\n"
        if spec["kind"] == "record":
            yield "@_dataclass(kw_only=True)"
            yield f"class {name}:"
            for field in spec["fields"]:
                yield "    " + field_declaration(field)
        elif spec["kind"] == "object":
            exports.append(name + "Protocol")
            members = methods.get(name, [])
            instance_methods = [m for m in members if not m["static"]]
            yield f"class {name}Protocol(_Protocol):"
            if not instance_methods:
                yield "    pass"
            for method in instance_methods:
                yield from emit_method(method, protocol=True)
            yield "\n"
            yield f"class {name}(_Object, {name}Protocol):"
            if not members:
                yield "    pass"
            for method in members:
                yield ""
                yield from emit_method(method)
        elif spec["kind"] in ("enum", "error"):
            yield from emit_enum(name, spec)
        else:
            raise ValueError(f"Unknown SDK type: {name}: {spec['kind']}")
    for method in methods[None]:
        exports.append(method["name"])
        yield "\n"
        yield from emit_method(method)
    yield "\n__all__ = ["
    for name in exports:
        yield f"    {name!r},"
    yield "]\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("schema", type=Path)
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    schema = json.loads(args.schema.read_text())
    args.destination.mkdir(parents=True, exist_ok=True)
    (args.destination / "terminal_engine_bindings.py").write_text("\n".join(generate(schema)))


if __name__ == "__main__":
    main()
