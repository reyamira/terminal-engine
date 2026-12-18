"""Review construction, extensibility and foreign types in public rustdoc JSON."""

import json
from collections import defaultdict


# Rustdoc names the defining crate, not necessarily the dependency imported
# by the consumer (e.g. serde_core and wgpu_types). Keep this independent of
# Cargo's build graph: a private dependency is not a public commitment.
# Entries are cumulative: minimal, then default, then all features.
BOUNDARIES = {
    "terminal-engine": (
        "serde_core",
        "libghostty_vt schemars serde_json",
        "accesskit render_interop uuid wgpu wgpu_types winit",
    ),
    "terminal-engine-operations": (
        "opcon schemars serde_core serde_json terminal_engine",
        "rmcp tokio tokio_util",
        "iroh_base terminal_engine_remote",
    ),
    "terminal-engine-remote": (
        "iroh iroh_base iroh_relay libghostty_vt serde_core serde_json "
        "terminal_engine tokio tokio_util uuid",
        "",
        "futures_core",
    ),
    "terminal-engine-vt": ("bitflags libghostty_vt_sys", "", "log"),
    "terminal-engine-vt-sys": ("", "", ""),
    "terminal-engine-glyphon": (
        "cosmic_text fontdb swash ttf_parser wgpu wgpu_types zeno", "", "",
    ),
    "terminal-engine-render-interop": ("ash rustix wgpu wgpu_hal", "", ""),
}


def boundary_errors(package, feature_set, external_types):
    levels = ("minimal", "default", "all")
    allowed = " ".join(BOUNDARIES[package][:levels.index(feature_set) + 1]).split()
    return [f"{package} ({feature_set}): unreviewed public dependency: {crate}"
            for crate in sorted(set(external_types).difference(allowed))]


def public_requirements(package, external_types):
    """Show Cargo constraints alongside rustdoc paths, which omit versions."""
    providers = {
        "serde_core": "serde", "futures_core": "futures-util",
        "wgpu_types": "wgpu", "wgpu_hal": "wgpu", "iroh_base": "iroh",
        "libghostty_vt": "terminal-engine-vt", "libghostty_vt_sys": "terminal-engine-vt-sys",
        "render_interop": "terminal-engine-render-interop",
    }
    names = {providers.get(crate, crate) for crate in external_types}
    result = defaultdict(set)
    for dep in package["dependencies"]:
        if dep["kind"] is None and (dep["name"] in names or dep["name"].replace("-", "_") in names):
            result[dep["name"]].add(dep["req"])
    return {name: sorted(reqs) for name, reqs in result.items()}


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


def construction(item, index, *, variant=False):
    """Describe external construction syntax, not constructor methods or inhabitation."""
    data = item['inner']['variant' if variant else 'struct']
    shape = data['kind']
    fields = []
    private = False
    if isinstance(shape, str):
        kind = 'unit'
    else:
        kind, payload = next(iter(shape.items()))
        if kind == 'tuple':
            identifiers = payload
        else:
            identifiers = payload['fields']
            private = payload['has_stripped_fields']
        for position, identifier in enumerate(identifiers):
            field = index.get(str(identifier))
            if field is None or (not variant and field['visibility'] != 'public'):
                private = True
            else:
                fields.append(str(position) if kind == 'tuple' else field['name'])
    extensibility = 'open' if 'non_exhaustive' in item['attrs'] else 'closed'
    return {
        'kind': kind,
        'extensibility': extensibility,
        'constructible': extensibility == 'closed' and not private,
        'public_fields': fields,
        'has_private_fields': private,
    }


def surface(path):
    doc = json.loads(path.read_bytes())
    paths = doc['paths']
    enums = {}
    structs = {}
    variants = {}
    exposures = defaultdict(set)
    for identifier, item in doc['index'].items():
        if item['crate_id'] != 0:
            continue
        kind, data = next(iter(item['inner'].items()))
        if kind == 'impl':
            # Impl headers carry foreign trait/type bounds even though their
            # visibility is "default". Blanket impls are generated noise.
            if data['blanket_impl'] is not None or data['is_synthetic']:
                continue
        elif item['visibility'] != 'public' and kind != 'variant':
            continue
        if kind == 'enum' and identifier in paths:
            name = '::'.join(paths[identifier]['path'])
            enums[name] = 'open' if 'non_exhaustive' in item['attrs'] else 'closed'
            for variant_id in data['variants']:
                variant = doc['index'][str(variant_id)]
                variants[f"{name}::{variant['name']}"] = construction(
                    variant, doc['index'], variant=True)
        elif kind == 'struct' and identifier in paths:
            name = '::'.join(paths[identifier]['path'])
            structs[name] = construction(item, doc['index'])
        # Type definitions and impl headers also carry bounds and associated
        # types. Looking only at functions misses dependency coupling there.
        if kind not in {
            'use', 'function', 'type_alias', 'struct_field', 'trait', 'trait_alias',
            'constant', 'static', 'struct', 'enum', 'union', 'impl', 'assoc_type',
            'assoc_const', 'variant',
        }:
            continue
        for ref in referenced_ids(data):
            target = paths.get(str(ref))
            if not target or not target['crate_id']:
                continue
            crate = doc['external_crates'][str(target['crate_id'])]['name']
            if crate not in {'core', 'alloc', 'std'}:
                exposures[crate].add('::'.join(target['path']))
    return {
        'enums': enums,
        'structs': structs,
        'variants': variants,
        'external_types': {k: sorted(v) for k, v in exposures.items()},
    }


def report(baseline, current, destination, *, package, feature_set, baseline_package, current_package):
    result = {"baseline": surface(baseline), "candidate": surface(current)}
    for side, metadata in (("baseline", baseline_package), ("candidate", current_package)):
        result[side]["public_requirements"] = public_requirements(metadata, result[side]["external_types"])
    before = result["baseline"]["public_requirements"]
    after = result["candidate"]["public_requirements"]
    result["changed_requirements"] = sorted(
        name for name in before.keys() | after.keys() if before.get(name) != after.get(name)
    )
    errors = boundary_errors(package, feature_set, result["candidate"]["external_types"])
    result["boundary_errors"] = errors
    destination.write_text(json.dumps(result, sort_keys=True, indent=2) + "\n")
    return errors
