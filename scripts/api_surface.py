"""Review enum extensibility and foreign types using the release's public rustdoc JSON."""

import json
from collections import defaultdict


def referenced_ids(value):
    if isinstance(value, list):
        for child in value:
            yield from referenced_ids(child)
    elif isinstance(value, dict):
        for key, child in value.items():
            if key == 'id' and isinstance(child, int):
                yield child
            else:
                yield from referenced_ids(child)


def surface(path):
    doc = json.loads(path.read_bytes())
    paths = doc['paths']
    enums = {}
    exposures = defaultdict(set)
    for identifier, item in doc['index'].items():
        if item['crate_id'] != 0 or item['visibility'] != 'public':
            continue
        kind, data = next(iter(item['inner'].items()))
        if kind == 'enum':
            name = '::'.join(paths[identifier]['path'])
            enums[name] = 'open' if 'non_exhaustive' in item['attrs'] else 'closed'
        # Skip generated blanket impls and private details. Record type references,
        # not all linked crates. Aliases and macros can hide additional exposure.
        if kind not in {'use', 'function', 'type_alias', 'struct_field', 'trait', 'constant', 'static'}:
            continue
        for ref in referenced_ids(data):
            target = paths.get(str(ref))
            if not target or not target['crate_id']:
                continue
            crate = doc['external_crates'][str(target['crate_id'])]['name']
            if crate not in {'core', 'alloc', 'std'}:
                exposures[crate].add('::'.join(target['path']))
    return {'enums': enums, 'external_types': {k: sorted(v) for k, v in exposures.items()}}


def report(baseline, current, destination):
    result = {'baseline': surface(baseline), 'candidate': surface(current)}
    destination.write_text(json.dumps(result, sort_keys=True, indent=2) + '\n')
