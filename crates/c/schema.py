"""Select native features at build time and validate trusted SDKs before generation."""
import argparse
import ctypes as c
import json
import os
from pathlib import Path


class Buffer(c.Structure):
    _fields_ = [("data", c.c_void_p), ("length", c.c_size_t)]


def library_schema(path):
    lib = c.CDLL(str(path.resolve()))
    version = lib.te_interop_abi_version
    version.argtypes, version.restype = [], c.c_uint32
    abi = version()
    if abi >> 16 != 1 or abi < 0x10002:
        raise ValueError(f"native SDK requires ABI 1.2 or newer in family 1: {abi:#010x}")
    lib.te_sdk_schema.argtypes = [c.POINTER(Buffer)]
    lib.te_sdk_schema.restype = c.c_uint32
    lib.te_interop_buffer_free.argtypes = [Buffer]
    lib.te_interop_buffer_free.restype = None
    data = Buffer()
    status = lib.te_sdk_schema(c.byref(data))
    try:
        if status:
            raise ValueError(f"cannot read SDK schema: status {status}")
        return json.loads(c.string_at(data.data, data.length))
    finally:
        lib.te_interop_buffer_free(data)


def select(features):
    schema = json.loads(Path(__file__).with_name('schema.json').read_text())
    enabled = [f for f in schema['features'] if f in features]
    if not enabled or enabled != schema['features'][:len(enabled)] or set(enabled) != set(features):
        raise ValueError(f"invalid SDK features: {features}")
    schema['features'] = enabled
    schema['types'] = {k: v for k, v in schema['types'].items() if v['feature'] in enabled}
    schema['methods'] = [m for m in schema['methods'] if m['feature'] in enabled]
    return schema


def compatible(old, new):
    # The wire protocol is positional. Even appending a field breaks old readers.
    # Extend it with new methods and new named types instead.
    if not set(old['features']).issubset(new['features']):
        raise ValueError('SDK removed a required feature')
    for name, descriptor in old['types'].items():
        if new['types'].get(name) != descriptor:
            raise ValueError(f'incompatible SDK type: {name}')
    methods = {(m['owner'], m['name']): m for m in new['methods']}
    for method in old['methods']:
        key = method['owner'], method['name']
        if methods.get(key) != method:
            raise ValueError(f'incompatible SDK method: {key}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest='command', required=True)
    commands.add_parser('build').add_argument('output', type=Path)
    dump = commands.add_parser('dump')
    dump.add_argument('library', type=Path)
    dump.add_argument('output', type=Path)
    dump.add_argument('--features', default='')
    check = commands.add_parser('check')
    check.add_argument('library', type=Path)
    check.add_argument('schema', type=Path)
    check.add_argument('--baseline', type=Path)
    args = parser.parse_args()
    if args.command == 'build':
        features = ['local', *(name.lower() for name in ('REMOTE', 'DEVICE', 'DIRECTORY')
                               if 'CARGO_FEATURE_' + name in os.environ)]
        schema = select(features)
    else:
        schema = library_schema(args.library)
        if args.command == 'check':
            if schema != json.loads(args.schema.read_text()):
                raise ValueError('installed schema does not match the shared library')
            if args.baseline:
                compatible(json.loads(args.baseline.read_text()), schema)
            print('--' + schema['features'][-1] if len(schema['features']) > 1 else '')
            return
        for feature in filter(None, args.features.split(',')):
            if feature not in schema['features']:
                raise ValueError(f'library missing requested feature: {feature}')
        # Never emit source from foreign, unchecked identifiers. Only generate the
        # methods known to this checkout, after confirming their exact layouts.
        expected = select(schema['features'])
        compatible(expected, schema)
        schema = expected
    args.output.write_text(json.dumps(schema, separators=(',', ':')) + '\n')


if __name__ == '__main__':
    main()
