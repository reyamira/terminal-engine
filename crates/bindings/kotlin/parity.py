"""Generate a typed consumer that requires every installed SDK declaration."""

import json
from pathlib import Path
import re
import sys


SCALARS = {
    "()": "Unit", "bool": "Boolean", "u8": "UByte", "i8": "Byte",
    "u16": "UShort", "i16": "Short", "u32": "UInt", "i32": "Int",
    "u64": "ULong", "i64": "Long", "f32": "Float", "f64": "Double",
    "String": "String", "Vec<u8>": "ByteArray", "HashMap<String,String>": "Map<String, String>",
}


def camel(name):
    first, *rest = name.split("_")
    return first + "".join(word.capitalize() for word in rest)


def public_type(name, types):
    if name in SCALARS:
        return SCALARS[name]
    if name.startswith("Option<"):
        return public_type(name[7:-1], types) + "?"
    if name.startswith("Vec<"):
        return "List<" + public_type(name[4:-1], types) + ">"
    if types.get(name, {}).get("kind") == "error":
        return name.removesuffix("Error") + "Exception"
    return name


def generate(schema):
    types, methods = schema["types"], schema["methods"]
    if schema["features"] != ["local", "remote", "device", "directory"]:
        raise ValueError("Kotlin acceptance requires all four SDK features")
    lines = ["@file:Suppress(\"UNUSED_VARIABLE\", \"UNUSED_PARAMETER\")",
             "import uniffi.terminal_engine_bindings.*", ""]
    # Typed calls check the installed declarations without generating a callable-
    # reference class for every method and constructor.
    for index, method in enumerate(methods):
        owner, name = method["owner"], camel(method["name"])
        parameters = [f"arg{i}: {public_type(a['type'], types)}" for i, a in enumerate(method["args"])]
        arguments = ", ".join(f"arg{i}" for i in range(len(method["args"])))
        if owner and not method["static"]:
            parameters.insert(0, f"receiver: {owner}")
            target = "receiver."
        else:
            target = f"{owner}." if owner else ""
        result = public_type(method["return"], types)
        lines.append(f"private fun method{index}({', '.join(parameters)}): {result} = {target}`{name}`({arguments})")
    lines.extend(["private fun callbackSignature(listener: EventListener, sequence: ULong, event: Event): Unit = listener.onEvent(sequence, event)", ""])
    checks = []
    for index, (name, spec) in enumerate(types.items()):
        public = public_type(name, types)
        checks.append(f"        check({public}::class.java.name == {json.dumps('uniffi.terminal_engine_bindings.' + public)})")
        if spec["kind"] == "object":
            checks.append(f"        check(Disposable::class.java.isAssignableFrom({public}::class.java))")
        definitions = []
        if spec["kind"] == "record":
            definitions.append((public, spec["fields"], True))
        elif "variants" in spec:
            flat = spec["kind"] == "enum" and not any(v["fields"] for v in spec["variants"])
            if flat:
                constants = [re.sub(r"(?<=[a-z0-9])(?=[A-Z])", "_", v["name"]).upper() for v in spec["variants"]]
                checks.append(f"        check({public}.values().map {{ it.name }} == listOf({', '.join(json.dumps(c) for c in constants)}))")
            else:
                for variant in spec["variants"]:
                    variant_type = f"{public}.{variant['name']}"
                    fields = variant["fields"]
                    if variant.get("tuple"):
                        fields = [dict(f, name=f"v{i}") for i, f in enumerate(fields, 1)]
                    definitions.append((variant_type, fields, bool(fields) or spec["kind"] == "error"))
                    checks.append(f"        check({public}::class.java.isAssignableFrom({variant_type}::class.java))")
        for definition_index, (target, fields, constructor) in enumerate(definitions):
            identifier = f"type{index}_{definition_index}"
            if constructor:
                parameters = ", ".join(f"arg{i}: {public_type(f['type'], types)}" for i, f in enumerate(fields))
                arguments = ", ".join(f"arg{i}" for i in range(len(fields)))
                lines.append(f"private fun {identifier}({parameters}): {target} = {target}({arguments})")
            else:
                lines.append(f"private val {identifier}: {target} = {target}")
            if fields:
                lines.append(f"private fun {identifier}Fields(value: {target}) {{")
                for field_index, field in enumerate(fields):
                    lines.append(f"    val field{field_index}: {public_type(field['type'], types)} = value.`{camel(field['name'])}`")
                lines.append("}")
        lines.append("")
    lines.extend(["object ApiParity {", "    @JvmStatic", "    fun main(args: Array<String>) {",
                  "        uniffiEnsureInitialized()", *checks,
                  f'        println("Kotlin installed schema parity: {len(methods)} methods, {len(types)} types, all fields and variants")',
                  "    }", "}"])
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    Path(sys.argv[2]).write_text(generate(json.loads(Path(sys.argv[1]).read_text())), encoding="utf-8")
