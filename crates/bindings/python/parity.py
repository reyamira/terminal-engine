"""Check every generated declaration against the loaded native SDK and baseline."""

import ctypes
import dataclasses
from enum import Enum
import inspect
import json
from pathlib import Path
import re
import sys
import terminal_engine_bindings as te

baseline = json.loads(Path(sys.argv[1]).read_text())
installed = json.loads(Path(sys.argv[2]).read_text())
assert set(baseline['features']).issubset(json.loads(te.native_build_info())['features'])
assert Path(te.__file__).resolve().is_relative_to(Path(sys.argv[3]).resolve()), te.__file__
buffer = te._Buffer()
try:
    status = te._lib.te_sdk_schema(ctypes.byref(buffer))
    assert status == 0, status
    native = json.loads(ctypes.string_at(buffer.data, buffer.len))
finally:
    te._lib.te_interop_buffer_free(buffer)
assert native == installed, 'Loaded library differs from its installed schema'
assert te._types == baseline['types'], 'Generated client omitted or changed SDK types'
assert set(te._methods) == {
    ((method['owner'] + '.' if method['owner'] else '') + method['name']).encode('ascii')
    for method in baseline['methods']
}, 'Generated client omitted or added method bindings'

primitives = {
    '()': 'None', 'bool': 'bool', 'String': 'str', 'Vec<u8>': 'bytes',
    'HashMap<String,String>': 'dict[str, str]', 'f32': 'float', 'f64': 'float',
    **{f'{sign}{width}': 'int' for sign in 'iu' for width in (8, 16, 32, 64)},
}


def annotation(name):
    if name in primitives:
        return primitives[name]
    if name.startswith('Option<'):
        return annotation(name[7:-1]) + ' | None'
    if name.startswith('Vec<'):
        return 'list[' + annotation(name[4:-1]) + ']'
    return name


def constant(name):
    return re.sub(r'(?<=[a-z0-9])(?=[A-Z])', '_', name).upper()


def fields_match(cls, fields):
    actual = dataclasses.fields(cls)
    assert [(f.name, f.type) for f in actual] == [
        (f['name'], annotation(f['type'])) for f in fields
    ], cls
    for actual_field, field in zip(actual, fields, strict=True):
        assert actual_field.default == field.get('default', dataclasses.MISSING), (cls, field)


for name, descriptor in baseline['types'].items():
    assert name in te.__all__, name
    cls = getattr(te, name)
    assert isinstance(cls, type), name
    assert native['types'][name] == descriptor, name
    kind = descriptor['kind']
    if kind == 'record':
        fields_match(cls, descriptor['fields'])
    elif kind == 'object':
        assert issubclass(cls, te._Object), name
    elif kind in ('enum', 'error'):
        variants = descriptor['variants']
        if kind == 'enum' and not any(v['fields'] for v in variants):
            assert issubclass(cls, Enum), name
            assert [(v.name, v.value) for v in cls] == [
                (constant(v['name']), i) for i, v in enumerate(variants)
            ], name
        else:
            if kind == 'error':
                assert issubclass(cls, Exception), name
            assert len(cls._variants) == len(variants), name
            for index, variant in enumerate(variants):
                member = variant['name'] if kind == 'error' else constant(variant['name'])
                subtype = getattr(cls, member)
                assert subtype is cls._variants[index], (name, member)
                assert issubclass(subtype, cls), (name, member)
                fields_match(subtype, variant['fields'])
    else:
        raise AssertionError(('Unknown schema type kind', name, kind))

available = {(m['owner'], m['name']): m for m in native['methods']}
for method in baseline['methods']:
    owner, name = method['owner'], method['name']
    assert available[owner, name] == method, (owner, name)
    target = getattr(te, owner) if owner else te
    function = getattr(target, name)
    assert callable(function), (owner, name)
    signature = inspect.signature(function)
    parameters = list(signature.parameters.values())
    receiver = ['self'] if owner and not method['static'] else []
    assert [p.name for p in parameters] == receiver + [a['name'] for a in method['args']], (owner, name)
    for parameter, argument in zip(parameters[len(receiver):], method['args'], strict=True):
        assert parameter.annotation == annotation(argument['type']), (owner, name, argument)
        assert parameter.default == argument.get('default', inspect.Parameter.empty), (owner, name, argument)
    assert signature.return_annotation == annotation(method['return']), (owner, name)
    key = ((owner + '.' if owner else '') + name).encode('ascii')
    arguments = ([] if method['static'] else [owner]) + [a['type'] for a in method['args']]
    assert te._methods[key] == (arguments, method['return'], method['error']), key
print(f"Python loaded API parity: {len(baseline['methods'])} methods, {len(baseline['types'])} types")
