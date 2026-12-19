#!/usr/bin/env python3
"""Compare published Rust contracts without compiling or linking Ghostty."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

sys.dont_write_bytecode = True  # Release helpers must not dirty the checkout.
import api_surface
from release_versions import parse_version


ROOT = Path(__file__).resolve().parents[1]
# Keep the released package boundary explicit: deleting a workspace member must
# not silently delete its compatibility check. New published crates join here.
RELEASED = set(api_surface.BOUNDARIES)
# These select native linking or generator binaries, not additional Rust APIs.
BUILD_FEATURES = {
    "terminal-engine-vt": {"link-dynamic", "pkg-config"},
    "terminal-engine-vt-sys": {"link-dynamic", "pkg-config", "bindgen-tool"},
}
CARGO = ["cargo", "+nightly"]
FEATURE_SETS = ("all", "default", "minimal")


def packages(manifest, target, *, workspace=False):
    result = subprocess.check_output([
        *CARGO, "metadata", "--format-version=1", "--manifest-path", manifest,
        *(["--locked", "--no-deps"] if workspace else ["--filter-platform", target]),
    ])
    metadata = json.loads(result)
    members = set(metadata["workspace_members"])
    return {p["name"]: p for p in metadata["packages"]
            if not workspace or p["id"] in members}


def api_features(package):
    return sorted(package["features"].keys() - BUILD_FEATURES.get(package["name"], set()))


def expanded_features(package, selected):
    """Follow local aliases, retaining unknown and dependency feature edges."""
    features = package["features"]
    optional_dependencies = {dep.get("rename") or dep["name"]
                             for dep in package.get("dependencies", []) if dep["optional"]}
    expanded = set()
    pending = list(selected)
    while pending:
        feature = pending.pop()
        if feature not in expanded:
            expanded.add(feature)
            pending.extend(features.get(feature, []))
            if "/" in feature:
                alias, _ = feature.split("/", 1)
                # Strong edges enable an optional dependency's same-named feature.
                if alias in optional_dependencies and alias in features:
                    pending.append(alias)
    return expanded


def default_features(package):
    return sorted(expanded_features(package, package["features"].get("default", [])))


def feature_edges(package, name):
    """Resolve feature effects, including Cargo's dependency activation rules."""
    expanded = expanded_features(package, [name])
    dependencies = package.get("dependencies", [])
    enabled = {dep.get("rename") or dep["name"] for dep in dependencies if not dep["optional"]}
    for edge in expanded:
        if edge.startswith("dep:"):
            enabled.add(edge[4:])
        elif "/" in edge:
            alias, _ = edge.split("/", 1)
            if not alias.endswith("?"):
                enabled.add(alias)

    effects = {f"dep:{alias}" for alias in enabled}
    for dependency in dependencies:
        alias = dependency.get("rename") or dependency["name"]
        if alias in enabled:
            effects.update(f"{alias}/{feature}" for feature in dependency["features"])
            if dependency["uses_default_features"]:
                effects.add(f"{alias}/default")
    for edge in expanded - {name}:
        if "/" in edge:
            alias, feature = edge.split("/", 1)
            if alias.endswith("?") and alias[:-1] in enabled:
                edge = f"{alias[:-1]}/{feature}"
        effects.add(edge)
    return effects


def removed_feature_edges(old, new, name):
    before = feature_edges(old, name)
    after = feature_edges(new, name)
    # A strong dependency feature also preserves a formerly conditional edge.
    return sorted(edge for edge in before - after
                  if not ("?/" in edge and edge.replace("?/", "/", 1) in after))


def manifest_surface(package):
    return {
        "version": package["version"],
        "rust_version": package["rust_version"],
        "features": package["features"],
        "default_features": default_features(package),
        "dependencies": [{key: dep[key] for key in
                          ("name", "rename", "req", "kind", "optional", "uses_default_features", "features", "target")}
                         for dep in package["dependencies"]],
    }


def manifest_breaks(old, new):
    removed = old["features"].keys() - new["features"].keys()
    changes = [f"removed feature: {name}" for name in sorted(removed)]
    if "default" in old["features"] or "default" in new["features"]:
        changes.extend(f"removed default feature edge: {edge}"
                       for edge in removed_feature_edges(old, new, "default"))
    for name in sorted((old["features"].keys() & new["features"].keys()) - {"default"}):
        changes.extend(f"removed feature edge: {name} -> {edge}"
                       for edge in removed_feature_edges(old, new, name))
    return changes


def permits_breaking(old, new):
    before = parse_version(old["version"])[:3]
    after = parse_version(new["version"])[:3]
    return after[0] > before[0] or (before[0] == after[0] == 0 and after[1] > before[1])


def semver_check(baseline, candidate, report, *options):
    result = subprocess.run(["cargo", "semver-checks", *options,
                             "--baseline-rustdoc", baseline, "--current-rustdoc", candidate],
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    report.write_bytes(result.stdout)
    sys.stdout.buffer.write(result.stdout)
    sys.stdout.flush()
    return result.returncode


def baseline_manifest(directory, version, name, target, feature_set):
    # Each consumer selects one crate. A shared consumer unifies unrelated
    # default/optional features and hides feature-specific API removals.
    directory.mkdir(parents=True, exist_ok=True)
    manifest = directory / "Cargo.toml"
    (directory / "lib.rs").touch()
    header = '''[workspace]
[package]
name = "baseline-consumer"
version = "0.0.0"
edition = "2024"
[lib]
path = "lib.rs"
[dependencies]
'''
    manifest.write_text(header + f'{name} = "={version}"\n')
    published = packages(manifest, target)
    old = published[name]
    if old["version"] != version or old["source"] != "registry+https://github.com/rust-lang/crates.io-index":
        raise SystemExit(f"expected {name} {version} from crates.io")
    if feature_set != "default":
        features = api_features(old) if feature_set == "all" else []
        manifest.write_text(header + f'{name} = {{ version = "={version}", default-features = false, features = {json.dumps(features)} }}\n')
        # Populate the lockfile before using --locked.
        packages(manifest, target)
    return manifest, old


def render(manifest, package, destination, target, build, feature_set, *, current):
    # DOCS_RS bypasses Zig in the sys crate. Normal Cargo jobs must never
    # see a native build script that skipped linking.
    env = dict(os.environ, DOCS_RS="1", CARGO_TARGET_DIR=str(build), CARGO_BUILD_BUILD_DIR=str(build))
    library = next(t["name"] for t in package["targets"] if "lib" in t["kind"] or "rlib" in t["kind"])
    command = [*CARGO, "rustdoc", "--release", "--locked", "--lib", "--manifest-path", manifest,
               "--target", target, "-p", package["name"]]
    if current and feature_set != "default":
        command += ["--no-default-features"]
        if feature_set == "all" and (features := api_features(package)):
            command += ["--features", ",".join(features)]
    # Public inventory omits private/hidden items. Semver analysis needs them
    # to reason about visibility and sealed public traits.
    for view, flags in (("public", []), ("semver", ["--document-private-items", "--document-hidden-items"])):
        subprocess.run([*command, "--", "-Zunstable-options", "--output-format=json", *flags], check=True, env=env)
        output = destination / f"{package['name']}.{view}.json"
        shutil.copyfile(build / target / "doc" / f"{library}.json", output.with_suffix(".tmp"))
        output.with_suffix(".tmp").replace(output)


def compare(version, names, feature_sets):
    # Fail before generating JSON if a required tool is missing. Record exact
    # versions next to the reports; nightly JSON schemas change independently.
    tools = {"rustc": subprocess.check_output(["rustc", "+nightly", "-Vv"], text=True)}
    for command in ("public-api", "semver-checks"):
        tools[command] = subprocess.check_output(["cargo", command, "--version"], text=True).strip()
    target = subprocess.check_output(["rustc", "+nightly", "--print", "host-tuple"], text=True).strip()
    root = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target/graphics")).resolve() / "api-diff"
    reports = root / version
    reports.mkdir(parents=True, exist_ok=True)
    workspace = packages(ROOT / "Cargo.toml", target, workspace=True)
    current = {name: p for name, p in workspace.items() if p["publish"] != []}
    if missing := RELEASED - current.keys():
        raise SystemExit(f"Released packages disappeared: {', '.join(sorted(missing))}")
    if unknown := current.keys() - RELEASED:
        raise SystemExit(f"Classify new published packages in RELEASED: {', '.join(sorted(unknown))}")
    if names and (unknown := set(names) - current.keys()):
        raise SystemExit(f"Unknown published packages: {', '.join(sorted(unknown))}")
    selected = sorted(names or current)
    (reports / "tools.json").write_text(json.dumps({"target": target, **tools}, indent=2) + "\n")
    # Unpublished bindings have no registry baseline. Do not pretend their
    # generated ABI is covered by the published Rust compatibility check.
    (reports / "workspace.json").write_text(json.dumps({
        name: {"boundary": "published" if p["publish"] != [] else "unpublished",
               **manifest_surface(p)} for name, p in workspace.items()
    }, sort_keys=True, indent=2) + "\n")
    key = hashlib.sha256(Path(__file__).read_bytes())
    key.update(json.dumps([target, tools, {k: v for k, v in os.environ.items()
                                        if k.endswith(("RUSTFLAGS", "RUSTDOCFLAGS"))}], sort_keys=True).encode())
    baseline = reports / "baseline" / key.hexdigest()
    build = root / "metadata-build"
    failed = []
    for feature_set in feature_sets:
        destination = reports if feature_set == "all" else reports / feature_set
        old_docs = baseline / feature_set
        destination.mkdir(parents=True, exist_ok=True)
        old_docs.mkdir(parents=True, exist_ok=True)
        for name in selected:
            metadata = old_docs / f"{name}.metadata.json"
            if not metadata.is_file() or not all((old_docs / f"{name}.{view}.json").is_file() for view in ("public", "semver")):
                manifest, old = baseline_manifest(old_docs / name, version, name, target, feature_set)
                render(manifest, old, old_docs, target, build, feature_set, current=False)
                metadata.write_text(json.dumps(old))
            else:
                old = json.loads(metadata.read_bytes())
                print(f"Cached {version} baseline: {name} ({feature_set})", flush=True)
            manifest_report = {"baseline": manifest_surface(old), "candidate": manifest_surface(current[name]),
                               "breaking_changes": manifest_breaks(old, current[name])}
            (destination / f"{name}.features.json").write_text(json.dumps(manifest_report, sort_keys=True, indent=2) + "\n")
            breaking_release = permits_breaking(old, current[name])
            if manifest_report["breaking_changes"]:
                if not breaking_release:
                    failed.append(f"{name} ({feature_set} features)")
                print("\n".join(manifest_report["breaking_changes"]), flush=True)
            render(ROOT / "Cargo.toml", current[name], destination, target, build, feature_set, current=True)
            print(f"\nPublic API changes: {name} since {version} ({feature_set})", flush=True)
            public = f"{name}.public.json"
            violations = api_surface.report(
                old_docs / public, destination / public, destination / f"{name}.surface.json",
                package=name, feature_set=feature_set, baseline_package=old,
                current_package=current[name])
            if violations:
                print("\n".join(violations), flush=True)
                failed.append(f"{name} ({feature_set} dependency policy)")
            diff = subprocess.check_output([*CARGO, "public-api", "--color", "never", "--omit", "blanket-impls",
                                            "diff", old_docs / public, destination / public])
            (destination / f"{name}.txt").write_bytes(diff)
            sys.stdout.buffer.write(diff)
            sys.stdout.flush()
            semver = f"{name}.semver.json"
            # Cargo can infer a major change from an RC suffix alone. Use the
            # same numeric breaking boundary as the manifest checks.
            release_type = "major" if breaking_release else "minor"
            status = semver_check(old_docs / semver, destination / semver,
                                  destination / f"{name}.semver.txt",
                                  "--release-type", release_type)
            compatible_status = None
            if breaking_release:
                # A permitted breaking release normally skips compatibility
                # lints. Preserve a separate diagnostic run for API review.
                compatible_status = semver_check(
                    old_docs / semver, destination / semver,
                    destination / f"{name}.compatible.txt", "--release-type", "minor")
            (destination / f"{name}.status.json").write_text(json.dumps({
                "release_policy": release_type, "semver_exit_code": status,
                "compatible_diagnostic_exit_code": compatible_status,
                "breaking_release": breaking_release,
                "manifest_breaks": manifest_report["breaking_changes"],
            }, indent=2) + "\n")
            if status:
                failed.append(f"{name} ({feature_set})")
    if failed:
        raise SystemExit(f"Compatibility checks failed: {', '.join(failed)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline")
    parser.add_argument("--package", action="append", help="check one published crate; repeat to select more")
    parser.add_argument("--feature-set", choices=FEATURE_SETS, action="append", help="select a focused surface; default: all three")
    args = parser.parse_args()
    try:
        parse_version(args.baseline)
    except ValueError as error:
        parser.error(str(error))
    os.chdir(ROOT)
    compare(args.baseline, args.package, list(dict.fromkeys(args.feature_set or FEATURE_SETS)))


if __name__ == "__main__":
    main()
