"""Generate the Kotlin/JVM client from a feature-filtered Terminal Engine schema."""

import json
import re
import sys
from pathlib import Path
from textwrap import indent


# Kotlin type, read from a little-endian ByteBuffer, write to Arguments.
SCALARS = {
    "()": ("Unit", "Unit", None),
    "bool": ("Boolean", "readBool()", "writeBool({})"),
    "u8": ("UByte", "get().toUByte()", "write({}.toInt())"),
    "i8": ("Byte", "get()", "write({}.toInt())"),
    "u16": ("UShort", "short.toUShort()", "writeShort({}.toInt())"),
    "i16": ("Short", "short", "writeShort({}.toInt())"),
    "u32": ("UInt", "int.toUInt()", "writeInt({}.toInt())"),
    "i32": ("Int", "int", "writeInt({})"),
    "u64": ("ULong", "long.toULong()", "writeLong({}.toLong())"),
    "i64": ("Long", "long", "writeLong({})"),
    "f32": ("Float", "float", "writeInt({}.toRawBits())"),
    "f64": ("Double", "double", "writeLong({}.toRawBits())"),
    "String": ("String", "readString()", "writeString({})"),
    "Vec<u8>": ("ByteArray", "readBytes()", "writeBlob({})"),
    "HashMap<String,String>": ("Map<String, String>", "readMap()", "writeMap({})"),
}


def camel(name):
    first, *rest = name.split("_")
    return first + "".join(word.capitalize() for word in rest)


def constant(name):
    return re.sub(r"(?<=[a-z0-9])(?=[A-Z])", "_", name).upper()


def exception(name):
    return name.removesuffix("Error") + "Exception"


def kotlin(wire):
    if wire in SCALARS:
        return SCALARS[wire][0]
    if wire.startswith("Option<"):
        return kotlin(wire[7:-1]) + "?"
    if wire.startswith("Vec<"):
        return f"List<{kotlin(wire[4:-1])}>"
    return wire


def field_name(field):
    return f'`{camel(field["name"])}`'


def declaration(field):
    wire = field["type"]
    decl = f"{field_name(field)}: {kotlin(wire)}"
    if "default" in field:
        value = field["default"]
        suffix = {"u64": "uL", "i64": "L", "u32": "u", "u16": "u", "u8": "u"}
        decl += " = " + json.dumps(value) + suffix.get(wire, "")
    return decl


def fields_of(definition):
    yield from definition.get("fields", ())
    for variant in definition.get("variants", ()):
        yield from variant["fields"]


def contained(wire):
    while wire.startswith(("Option<", "Vec<")):
        wire = wire[wire.index("<") + 1:-1]
    return wire


def block(header, lines):
    return header + " {\n" + indent("\n".join(lines), "    ") + "\n}"


class Kotlin:
    def __init__(self, schema):
        self.schema = schema
        self.types = schema["types"]
        self.methods = schema["methods"]
        self.objects = {name for name, spec in self.types.items() if spec["kind"] == "object"}
        self.flat = {
            name for name, spec in self.types.items()
            if spec["kind"] == "enum" and not any(fields_of(spec))
        }
        # Only emit codecs for directions the SDK actually uses. Composite values
        # that own returned handles expose the same destroy/use API as objects.
        self.inputs = self.reachable(arg["type"] for method in self.methods for arg in method["args"])
        results = [wire for method in self.methods for wire in (method["return"], method["error"]) if wire]
        self.outputs = self.reachable(["Event", *results])
        self.owners = self.objects.copy()
        while True:
            more = {name for name, spec in self.types.items() if self.owned_fields(fields_of(spec))}
            if more <= self.owners:
                break
            self.owners.update(more)

    def reachable(self, roots):
        pending = list(roots)
        seen = set()
        while pending:
            name = contained(pending.pop())
            if name in self.types and name not in seen:
                seen.add(name)
                pending.extend(field["type"] for field in fields_of(self.types[name]))
        return seen

    def owned_fields(self, fields):
        return [field_name(f) for f in fields if contained(f["type"]) in self.owners]

    def read(self, wire):
        if wire in SCALARS:
            return SCALARS[wire][1]
        if wire.startswith("Option<"):
            return f"readOption {{ {self.read(wire[7:-1])} }}"
        if wire.startswith("Vec<"):
            return f"readList {{ {self.read(wire[4:-1])} }}"
        if wire in self.objects:
            return f"{wire}(readHandle())"
        return f"read{wire}()"

    def write(self, wire, value):
        if wire in SCALARS:
            return SCALARS[wire][2].format(value)
        if wire.startswith("Option<"):
            return f'writeOption({value}) {{ {self.write(wire[7:-1], "it")} }}'
        if wire.startswith("Vec<"):
            return f'writeList({value}) {{ {self.write(wire[4:-1], "it")} }}'
        if wire in self.flat:
            return f"writeInt({value}.ordinal)"
        return f"write{wire}({value})"

    def record(self, name, fields):
        params = ",\n".join("    var " + declaration(field) for field in fields)
        header = f"data class {name}(\n{params}\n)"
        body = []
        if owned := self.owned_fields(fields):
            header += " : Disposable"
            body.append(f'override fun destroy() = Disposable.destroy({", ".join(owned)})')
        return block(header, [*body, "companion object"])

    def enum(self, name, spec):
        variants = spec["variants"]
        if name in self.flat:
            body = [",\n".join(constant(v["name"]) for v in variants) + ";"]
            if name == "PhysicalKey":
                # The public integer key codes are the zero-based protocol ordinals.
                body.append("val value: Int get() = ordinal")
            return block(f"enum class {name}", [*body, "companion object"])

        is_error = spec["kind"] == "error"
        base = exception(name) if is_error else name
        header = "sealed class " + base
        if is_error:
            header += "(message: String) : Exception(message)"
        elif name in self.owners:
            header += " : Disposable"
        body, destroy = [], []
        for variant in variants:
            case, fields = variant["name"], variant["fields"]
            if variant.get("tuple"):
                # Public Kotlin tuple properties start at v1, unlike schema slots.
                fields = [dict(f, name=f"v{i}") for i, f in enumerate(fields, 1)]
            params = ", ".join("val " + declaration(f) for f in fields)
            if is_error:
                message = ", ".join(f'{camel(f["name"])}=${{{field_name(f)}}}' for f in fields)
                body.append(f'class {case}({params}) : {base}("{message}")')
            elif fields:
                body.append(f"data class {case}({params}) : {base}() {{ companion object }}")
            else:
                body.append(f"object {case} : {base}()")
            if owned := self.owned_fields(fields):
                destroy.append(f'is {case} -> Disposable.destroy({", ".join(owned)})')
        if destroy:
            body.append(block("override fun destroy() = when (this)", [*destroy, "else -> Unit"]))
        return block(header, [*body, "companion object"])

    def decoder(self, name, spec):
        result = exception(name) if spec["kind"] == "error" else name
        header = f"private fun ByteBuffer.read{name}(): {result} = "
        if spec["kind"] == "record":
            args = ",\n".join("    " + self.read(f["type"]) for f in spec["fields"])
            return header + f"{name}(\n{args}\n)"
        invalid = f'throw InternalException("Invalid {name} tag")'
        if name in self.flat:
            return header + f"{name}.entries.getOrNull(int) ?: {invalid}"
        cases = []
        for tag, variant in enumerate(spec["variants"]):
            value = f'{result}.{variant["name"]}'
            if variant["fields"] or spec["kind"] == "error":
                args = ", ".join(self.read(f["type"]) for f in variant["fields"])
                value += f"({args})"
            cases.append(f"{tag} -> {value}")
        return header + block("when (int)", [*cases, "else -> " + invalid])

    def encoder(self, name, spec):
        header = f"private fun Arguments.write{name}(value: {name})"
        if spec["kind"] == "record":
            return block(header, [self.write(f["type"], "value." + field_name(f)) for f in spec["fields"]])
        cases = []
        for tag, variant in enumerate(spec["variants"]):
            lines = [f"writeInt({tag})"]
            for i, field in enumerate(variant["fields"], 1):
                prop = f"v{i}" if variant.get("tuple") else field_name(field)
                lines.append(self.write(field["type"], "value." + prop))
            cases.append(block(f'is {name}.{variant["name"]} ->', lines))
        return block(header, [block("when (value)", cases)])

    def method(self, method, interface=False):
        args = method["args"]
        params = ", ".join(declaration(arg) for arg in args)
        signature = f'fun `{camel(method["name"])}`({params}): {kotlin(method["return"])}'
        if interface:
            return signature
        path = ".".join(filter(None, [method["owner"], method["name"]]))
        call = [f'"{path}"']
        borrows, writes = [], []
        if not method["static"]:
            signature = "override " + signature
            borrows.append(("nativeHandle", "_self"))
            writes.append("writeLong(_self)")
        if error := method["error"]:
            signature = f"@Throws({exception(error)}::class)\n" + signature
            call.append(f"error = ByteBuffer::read{error}")
        for arg in args:
            wire, prop = arg["type"], field_name(arg)
            if wire in ("Option<EventListener>", "EventListener"):
                call.append("listener = " + prop)
            elif wire in self.objects:
                ref = "_" + camel(arg["name"])
                borrows.append((prop + ".nativeHandle", ref))
                writes.append(f"writeLong({ref})")
            else:
                writes.append(self.write(wire, prop))
        call.append(block("write =", writes))
        expr = f'sdkCall({", ".join(call)}) {{ {self.read(method["return"])} }}'
        for handle, ref in reversed(borrows):
            expr = f'{handle}.borrow {{ {ref} ->\n{indent(expr, "    ")}\n}}'
        return signature + " =\n" + indent(expr, "    ")

    def object_api(self, name):
        methods = [m for m in self.methods if m["owner"] == name]
        instance = [m for m in methods if not m["static"]]
        static = [self.method(m) for m in methods if m["static"]]
        interface = [self.method(m, interface=True) for m in instance]
        yield block(f"interface {name}Interface", [*interface, "companion object"])
        header = f"open class {name} internal constructor(handle: Long) : {name}Interface, Disposable, AutoCloseable"
        yield block(header, [
            "internal val nativeHandle = NativeHandle(handle)",
            "val uniffiIsDestroyed: Boolean get() = nativeHandle.closed",
            "override fun destroy() = nativeHandle.close()",
            "override fun close() = destroy()",
            *(self.method(m) for m in instance),
            block("companion object", static) if static else "companion object",
        ])

    def generate(self):
        yield Path(__file__).with_name("runtime.kt").read_text(encoding="utf-8").rstrip()
        # Keep each JVM string constant below its modified UTF-8 size limit.
        schema = json.dumps(self.schema, separators=(",", ":"))
        chunks = (schema[offset:offset + 8192] for offset in range(0, len(schema), 8192))
        appends = ['append(' + json.dumps(chunk).replace("$", "\\$") + ')' for chunk in chunks]
        yield (
            "private fun expectedSdkSchema(): ByteArray = "
            + block(f"buildString({len(schema)})", appends)
            + ".toByteArray(Charsets.UTF_8)"
        )
        for name, spec in self.types.items():
            if name in self.objects:
                yield from self.object_api(name)
                continue
            if spec["kind"] == "record":
                yield self.record(name, spec["fields"])
            else:
                yield self.enum(name, spec)
            if name in self.inputs and name not in self.flat:
                yield self.encoder(name, spec)
            if name in self.outputs:
                yield self.decoder(name, spec)
        for method in self.methods:
            if method["owner"] is None:
                yield self.method(method)


def main(schema, destination):
    generator = Kotlin(json.loads(Path(schema).read_text(encoding="utf-8")))
    output = Path(destination) / "terminal_engine_bindings.kt"
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text("\n\n".join(generator.generate()) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main(*sys.argv[1:])
