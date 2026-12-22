"""Generate the Rust wire codecs and dispatcher for the enabled SDK methods."""

import json
import re
import sys
from pathlib import Path


IDENT = re.compile(r"\w+")
LISTENER = "Option<EventListener>"


def reachable(types, roots):
    """Follow record and variant fields, including types nested in containers."""
    pending = list(roots)
    seen = set()
    while pending:
        for name in IDENT.findall(pending.pop()):
            if name in seen or name not in types:
                continue
            item = types[name]
            if item["kind"] == "object":
                continue  # The registry handles Arc<T> in both directions.
            seen.add(name)
            for group in item.get("variants", [item]):
                pending.extend(field["type"] for field in group["fields"])
    return seen


def variant_expr(variant, values):
    """Use the same Rust shape for a match pattern and a decoded value."""
    path = f"Self::{variant['name']}"
    if variant.get("tuple"):
        return f"{path}({', '.join(values)})"
    if not values:
        return path
    fields = (f"{field['name']}: {value}" for field, value in zip(variant["fields"], values, strict=True))
    return path + " { " + ", ".join(fields) + " }"


def encode_impl(name, item):
    yield f"impl Encode for api::{name} {{"
    yield "    fn encode(&self, out: &mut Encoder) -> WireResult<()> {"
    if item["kind"] == "record":
        for field in item["fields"]:
            yield f"        self.{field['name']}.encode(out)?;"
    else:
        yield "        match self {"
        for tag, variant in enumerate(item["variants"]):
            bindings = [f"field{i}" for i in range(len(variant["fields"]))]
            pattern = variant_expr(variant, bindings)
            if not bindings:
                yield f"            {pattern} => {tag}u32.encode(out)?,"
                continue
            yield f"            {pattern} => {{"
            yield f"                {tag}u32.encode(out)?;"
            for binding in bindings:
                yield f"                {binding}.encode(out)?;"
            yield "            }"
        if item.get("non_exhaustive"):
            yield f'            _ => return Err("unsupported {name} variant".into()),'
        yield "        }"
    yield "        Ok(())"
    yield "    }"
    yield "}"
    yield ""


def decode_impl(name, item):
    yield f"impl Decode for api::{name} {{"
    yield "    fn decode(input: &mut Decoder<'_>) -> WireResult<Self> {"
    if item["kind"] == "record":
        yield "        Ok(Self {"
        for field in item["fields"]:
            yield f"            {field['name']}: Decode::decode(input)?,"
        yield "        })"
    else:
        yield "        match u32::decode(input)? {"
        for tag, variant in enumerate(item["variants"]):
            values = ["Decode::decode(input)?"] * len(variant["fields"])
            yield f"            {tag} => Ok({variant_expr(variant, values)}),"
        yield f'            tag => Err(format!("invalid {name} tag {{tag}}")),'
        yield "        }"
    yield "    }"
    yield "}"
    yield ""


def method_name(method):
    owner = method["owner"]
    return f"{owner}.{method['name']}" if owner else method["name"]


def method_arm(method, names):
    def rust_type(expr):
        return IDENT.sub(lambda m: names.get(m[0], m[0]), expr)

    owner, name = method["owner"], method["name"]
    yield f'        "{method_name(method)}" => {{'
    if not method["static"]:
        # Dot syntax supports both &self and self: Arc<Self> receivers.
        yield f"            let receiver: {names[owner]} = Decode::decode(input)?;"
        target = f"receiver.{name}"
    else:
        target = f"api::{owner}::{name}" if owner else f"api::{name}"

    args = []
    for index, arg in enumerate(method["args"]):
        if arg["type"] == LISTENER:
            args.append("listener")
        else:
            # SDK argument names can shadow the decoder, e.g. controller.key(input).
            local = f"arg{index}"
            yield f"            let {local}: {rust_type(arg['type'])} = Decode::decode(input)?;"
            args.append(local)
    yield "            input.finish()?;"
    call = f"{target}({', '.join(args)})"
    result = rust_type(method["return"])
    if method["error"]:
        error = rust_type(method["error"])
        yield f"            encode_result::<{result}, {error}>({call}, out)"
    else:
        yield f"            <{result} as Encode>::encode(&{call}, out).map_err(CallError::encoding)?;"
        yield "            Ok(0)"
    yield "        }"


def generate(schema):
    types, methods = schema["types"], schema["methods"]
    inputs, outputs, callbacks = [], ["Event"], []
    for method in methods:
        for arg in method["args"]:
            if arg["type"] == LISTENER:
                callbacks.append(f'"{method_name(method)}"')
            else:
                inputs.append(arg["type"])
        outputs.append(method["return"])
        if method["error"]:
            outputs.append(method["error"])

    encode = reachable(types, outputs)
    decode = reachable(types, inputs)
    names = {"HashMap": "std::collections::HashMap"}
    for name, item in types.items():
        rust = f"api::{name}"
        names[name] = f"Arc<{rust}>" if item["kind"] == "object" else rust
        if name in encode:
            yield from encode_impl(name, item)
        if name in decode:
            yield from decode_impl(name, item)

    yield """fn dispatch(
    method: &str,
    input: &mut Decoder<'_>,
    listener: Option<Box<dyn api::EventListener>>,
    out: &mut Encoder,
) -> CallResult<u32> {
    fn encode_result<T: Encode, E: Encode>(result: Result<T, E>, out: &mut Encoder) -> CallResult<u32> {
        match result {
            Ok(value) => {
                value.encode(out).map_err(CallError::encoding)?;
                Ok(0)
            }
            Err(error) => {
                error.encode(out).map_err(CallError::encoding)?;
                Ok(1)
            }
        }
    }
"""
    guard = "listener.is_some()"
    if callbacks:
        guard += f" && !matches!(method, {' | '.join(callbacks)})"
    yield f"    if {guard} {{"
    yield '        return Err(format!("unexpected listener for {method}").into());'
    yield "    }"
    yield "    match method {"
    for method in methods:
        yield from method_arm(method, names)
    yield '        _ => Err(format!("unknown SDK method {method}").into()),'
    yield "    }"
    yield "}"


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit("usage: python3 dispatch.py SCHEMA_JSON OUTPUT_RS")
    schema = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
    with Path(sys.argv[2]).open("w", encoding="utf-8") as output:
        for line in generate(schema):
            print(line, file=output)
