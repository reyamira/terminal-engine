#!/usr/bin/env python3
"""Generate the complete typed Go surface from an installed native SDK schema."""
import json
from pathlib import Path
import shutil
import subprocess
import sys


def exported(name):
    return "".join(part[:1].upper() + part[1:] for part in name.split("_"))


def main():
    schema_path, destination = map(Path, sys.argv[1:])
    schema = json.loads(schema_path.read_text())
    destination.mkdir(parents=True, exist_ok=True)
    types = schema["types"]
    declarations = {}

    def reserve(name, source):
        if name in declarations:
            raise ValueError(f"Go declaration collision: {name}: {declarations[name]} and {source}")
        declarations[name] = source

    for name in ("Option", "Some", "None", "APITypes", "APIMethods", "InternalError",
                 "EventListener", "EventListenerFunc", "ValidateSchema"):
        reserve(name, "Go runtime")
    for name, spec in types.items():
        reserve(name, "schema type")
        if spec["kind"] in ("enum", "error"):
            for variant in spec["variants"]:
                reserve(name + variant["name"], f"{name} variant")
        elif spec["kind"] == "record" and any("default" in f for f in spec["fields"]):
            reserve("Default" + name, f"{name} defaults")
    for method in schema["methods"]:
        name = exported(method["name"])
        if method["static"]:
            reserve((method["owner"] or "") + name, "schema function")
        elif name == "Close":
            raise ValueError(f"{method['owner']}.Close conflicts with object ownership")

    def go_type(name):
        scalar = {"String": "string", "bool": "bool", "()": "struct{}", "u8": "uint8", "u16": "uint16", "u32": "uint32", "u64": "uint64", "i8": "int8", "i16": "int16", "i32": "int32", "i64": "int64", "f32": "float32", "f64": "float64", "Option<EventListener>": "EventListener", "HashMap<String,String>": "map[string]string"}
        if name in scalar:
            return scalar[name]
        if name.startswith("Option<"):
            return "Option[" + go_type(name[7:-1]) + "]"
        if name.startswith("Vec<"):
            return "[]" + go_type(name[4:-1])
        return ("*" if types[name]["kind"] == "object" else "") + name

    lines = ['// Code generated from schema.json; DO NOT EDIT.', 'package terminalengine', '', 'import ("fmt"; "reflect")', '', 'const generatedSchema = ' + json.dumps(json.dumps(schema, separators=(",", ":"))), '', 'type Option[T any] struct { Value T; Present bool }', 'func Some[T any](value T) Option[T] { return Option[T]{Value:value, Present:true} }', 'func None[T any]() Option[T] { return Option[T]{} }', '']
    variants, objects = [], []
    for name, spec in types.items():
        kind = spec['kind']
        if kind == 'object':
            lines += [f'type {name} struct {{ *objectHandle }}']
            objects.append(name)
        elif kind == 'record':
            lines += [f'type {name} struct {{']
            for field in spec['fields']:
                lines += [f'{exported(field["name"])} {go_type(field["type"])} `json:"{field["name"]}"`']
            lines += ['}']
            if any('default' in f for f in spec['fields']):
                assignments = []
                for f in spec['fields']:
                    if 'default' not in f or f['default'] is None:
                        continue
                    value = json.dumps(f['default'])
                    assignments.append(f'{exported(f["name"])}:{value}')
                lines += [f'func Default{name}() {name} {{ return {name}{{' + ','.join(assignments) + '} }']
        elif kind == 'enum' and all(not v['fields'] for v in spec['variants']):
            lines += [f'type {name} uint32', 'const (']
            lines += [f'{name}{v["name"]} {name} = {i}' for i, v in enumerate(spec['variants'])]
            lines += [')']
        else:
            lines += [f'type {name} interface {{ is{name}()' + ('; error' if kind == 'error' else '') + ' }']
            for variant in spec['variants']:
                variant_name = name + variant['name']
                fields = variant['fields']
                lines += [f'type {variant_name} struct {{']
                lines += [f'{exported(f["name"])} {go_type(f["type"])} `json:"{f["name"]}"`' for f in fields]
                lines += ['}', f'func ({variant_name}) is{name}() {{}}']
                if kind == 'error':
                    args = ','.join('v.' + exported(f['name']) for f in fields)
                    lines += [f'func (v {variant_name}) Error() string {{ return fmt.Sprintf("{name}.{variant["name"]}: %v", []any{{{args}}}) }}']
                variants.append((name, variant['name'], variant_name))
        lines += ['']
    lines += ['var variantTypes = map[string]reflect.Type{']
    lines += [f'"{owner}.{variant}": reflect.TypeOf({typ}{{}}),' for owner, variant, typ in variants]
    lines += ['}', 'var objectFactories = map[string]func(*objectHandle) any{']
    lines += [f'"{name}": func(h *objectHandle) any {{ return &{name}{{h}} }},' for name in objects]
    lines += ['}', '']
    lines += ['func APITypes() map[string]reflect.Type { return map[string]reflect.Type{']
    lines += [f'"{name}": reflect.TypeOf((*{name})(nil)).Elem(),' for name in types]
    lines += ['} }', 'func APIMethods() map[string]reflect.Type { return map[string]reflect.Type{']
    for method in schema['methods']:
        owner = method['owner']
        full = (owner + '.' if owner else '') + method['name']
        public = ((owner or '') if method['static'] else f'(*{owner}).') + exported(method['name'])
        lines += [f'"{full}": reflect.TypeOf({public}),']
    lines += ['} }', '']
    for method in schema['methods']:
        owner, name = method['owner'], exported(method['name'])
        full = (owner + '.' if owner else '') + method['name']
        receiver = f'(self *{owner}) ' if owner and not method['static'] else ''
        public = (owner if owner and method['static'] else '') + name
        args = [f'arg{i} {go_type(arg["type"])}' for i, arg in enumerate(method['args'])]
        values = (['self'] if receiver else []) + [f'arg{i}' for i in range(len(args))]
        result = method['return']
        lines += [f'func {receiver}{public}(' + ','.join(args) + ') ' + ('error' if result == '()' else '(' + go_type(result) + ', error)') + ' {']
        if result == '()':
            lines += [f'return invoke("{full}", nil, []any{{' + ','.join(values) + '})']
        else:
            lines += [f'var result {go_type(result)}', f'err := invoke("{full}", &result, []any{{' + ','.join(values) + '})', 'return result, err']
        lines += ['}', '']
    (destination / 'api.go').write_text('\n'.join(lines) + '\n')
    (destination / 'go.mod').write_text('module github.com/reyamira/terminal-engine/sdk/go\n\ngo 1.23\n')
    for name in ('native.go', 'native_test.go', 'wire.go', 'bridge.c', 'bridge.h'):
        shutil.copyfile(Path(__file__).with_name(name), destination / name)
    shutil.copyfile(schema_path, destination / 'schema.json')
    for name in ('LICENSE-MIT', 'LICENSE-APACHE'):
        shutil.copyfile(Path(__file__).resolve().parent.parent / name, destination / name)
    subprocess.run(["gofmt", "-w", *(str(destination / name) for name in ('api.go', 'native.go', 'native_test.go', 'wire.go'))], check=True)


if __name__ == '__main__':
    main()
