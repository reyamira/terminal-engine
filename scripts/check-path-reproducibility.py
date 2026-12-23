#!/usr/bin/env python3
"""Compare scoped native, browser-host and WASM builds from unequal workspace roots.

Uses the production flag helpers, actual generated VT bindings/layouts, native
schema generator, and existing wasm-bindgen browser payloads. This is not a full
product build or proof of release determinism. All build evidence stays in the
required, initially absent output directory. Run only after the privacy changes
have joined.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
WASM = "wasm32-unknown-unknown"

BUILD_RS = r'''
use std::{env, fs, path::PathBuf};
fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    for name in ["bindings.rs", "layouts.rs"] {
        fs::copy(PathBuf::from("inputs").join(name), out.join(name)).unwrap();
    }
    // Exercise absolute include! paths and file! in a generated source file.
    fs::write(out.join("location.rs"),
        "pub const LOCATION: &str = file!();\n").unwrap();
}
'''
LIB_RS = r'''
#![allow(dead_code, non_camel_case_types, non_snake_case, non_upper_case_globals)]
#[cfg(not(te_probe_config))]
compile_error!("production helper lost the Cargo configuration rustflags");
mod bindings { include!(concat!(env!("OUT_DIR"), "/bindings.rs")); }
mod layouts { include!(concat!(env!("OUT_DIR"), "/layouts.rs")); }
include!(concat!(env!("OUT_DIR"), "/location.rs"));
#[no_mangle]
pub extern "C" fn generated_source_location() -> *const u8 { LOCATION.as_ptr() }
#[no_mangle]
pub extern "C" fn generated_source_location_len() -> usize { LOCATION.len() }
#[no_mangle]
pub extern "C" fn generated_abi_size() -> usize {
    std::mem::size_of::<bindings::RenderStateColors>()
}
'''
MAIN_RS = r'''
#[cfg(not(te_probe_config))]
compile_error!("production helper lost the Cargo configuration rustflags");
static JS: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/inputs/terminal_engine_wasm.js"));
static WASM: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/inputs/terminal_engine_wasm_bg.wasm"));
fn main() {
    // Make both complete generated payloads observable; do not optimize to lengths.
    use std::io::Write;
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(repro_path_probe::LOCATION.as_bytes()).unwrap();
    stdout.write_all(JS).unwrap();
    stdout.write_all(WASM).unwrap();
}
'''


def run(command, *, cwd, env, log):
    log.write("+ " + shlex.join(map(str, command)) + "\n")
    log.flush()
    subprocess.run(command, cwd=cwd, env=env, stdout=log, stderr=subprocess.STDOUT,
                   check=True, text=True)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def prepare(workspace, browser_pkg):
    scripts = workspace / "scripts"
    scripts.mkdir(parents=True)
    shutil.copy2(ROOT / "scripts/native-build-env.sh", scripts)
    policy = Path("crates/native/libghostty-vt-sys/native/compiler-paths.sh")
    (workspace / policy).parent.mkdir(parents=True)
    shutil.copy2(ROOT / policy, workspace / policy)
    native = workspace / "crates/c"
    (native / "contract").mkdir(parents=True)
    for name in ("schema.py", "schema.json", "terminal-engine-interop.h"):
        shutil.copy2(ROOT / "crates/c" / name, native / name)
    for name in ("generate.py", "wire.h", "wire.c"):
        shutil.copy2(ROOT / "crates/c/contract" / name, native / "contract" / name)
    probe = workspace / "probe"
    (probe / "src").mkdir(parents=True)
    (probe / "inputs").mkdir()
    for name in ("bindings.rs", "layouts.rs"):
        shutil.copy2(ROOT / "crates/native/libghostty-vt-sys/src" / name, probe / "inputs" / name)
    for name in ("terminal_engine_wasm.js", "terminal_engine_wasm_bg.wasm"):
        shutil.copy2(browser_pkg / name, probe / "inputs" / name)
    (probe / "Cargo.toml").write_text('''[package]
name = "repro-path-probe"
version = "0.0.0"
edition = "2021"
build = "build.rs"
[lib]
crate-type = ["cdylib", "rlib"]
[[bin]]
name = "browser-host-path-probe"
path = "src/main.rs"
[profile.release]
debug = 1
strip = false
''')
    (probe / "build.rs").write_text(BUILD_RS)
    (probe / "src/lib.rs").write_text(LIB_RS)
    (probe / "src/main.rs").write_text(MAIN_RS)
    config = workspace / ".cargo"
    config.mkdir()
    (config / "config.toml").write_text(
        '[build]\nrustflags = ["--cfg=te_probe_config", "--check-cfg=cfg(te_probe_config)"]\n')


def build(workspace, host, environment, cc):
    env = environment.copy()
    env.update(CARGO_TARGET_DIR=str(workspace / "target/compiler-output"),
               ZIG_GLOBAL_CACHE_DIR=str(workspace / "target/zig-cache"),
               CARGO_INCREMENTAL="0", SOURCE_DATE_EPOCH="0",
               CARGO_FEATURE_REMOTE="1", CARGO_FEATURE_DEVICE="1", CARGO_FEATURE_DIRECTORY="1")
    out = workspace / "target/generated-native"
    out.mkdir(parents=True)
    with (workspace / "build.log").open("w") as log:
        run([sys.executable, "-I", "schema.py", "build", out / "schema.json"],
            cwd=workspace / "crates/c", env=env, log=log)
        run([sys.executable, "-I", "crates/c/contract/generate.py", out / "schema.json", out],
            cwd=workspace, env=env, log=log)
        # Keep the shell arrays intact; use the exact same helpers as production.
        script = r'''
set -euo pipefail
root=$1; host=$2; shift 2
source "$root/scripts/native-build-env.sh"
te_native_build_env "$root"
te_native_cflags "$root"
"$@" "${TE_NATIVE_C_FLAGS[@]}" -std=c11 -O2 -g -I "$root/crates/c" -I "$root/crates/c/contract" -I "$root/target/generated-native" -c "$root/target/generated-native/sdk-schema.c" -o "$root/target/generated-native/sdk-schema.o"
"$@" "${TE_NATIVE_C_FLAGS[@]}" -std=c11 -O2 -g -I "$root/crates/c" -I "$root/crates/c/contract" -I "$root/target/generated-native" -c "$root/crates/c/contract/wire.c" -o "$root/target/generated-native/wire.o"
for target in "$host" wasm32-unknown-unknown; do
    (
        te_native_rustflags "$root" "$target"
        args=(--lib)
        [[ $target != "$host" ]] || args+=(--bin browser-host-path-probe)
        cargo build --offline --release --target "$target" --manifest-path "$root/probe/Cargo.toml" "${TE_NATIVE_CARGO_FLAGS[@]}" "${args[@]}"
    )
done
'''
        run(["bash", "-c", script, "paired-build", workspace, host, *cc],
            cwd=workspace, env=env, log=log)
    target = workspace / "target/compiler-output"
    return {
        "native-generated-c": out / "sdk-schema.o",
        "native-wire-c": out / "wire.o",
        "native-generated-rust": target / host / "release/librepro_path_probe.so",
        "browser-host": target / host / "release/browser-host-path-probe",
        "wasm-generated-rust": target / WASM / "release/repro_path_probe.wasm",
    }


def elf_sections(path):
    text = subprocess.check_output(["readelf", "-SW", path], text=True)
    data = path.read_bytes()
    result = {}
    for line in text.splitlines():
        match = re.match(r"\s*\[\s*\d+\]\s+(\S+)\s+(\S+)\s+[0-9a-fA-F]+\s+([0-9a-fA-F]+)\s+([0-9a-fA-F]+)", line)
        if match:
            name, kind, offset, size = match.groups()
            if kind != "NOBITS":
                start, length = int(offset, 16), int(size, 16)
                result[name] = {"size": length, "sha256": digest(data[start:start + length])}
    return result


def wasm_sections(data):
    def uint(offset):
        value = shift = 0
        while True:
            byte = data[offset]
            offset += 1
            value |= (byte & 127) << shift
            if byte < 128:
                return value, offset
            shift += 7
    result, offset, index = {}, 8, 0
    while offset < len(data):
        section = data[offset]
        size, start = uint(offset + 1)
        name = str(section)
        if section == 0:
            length, content = uint(start)
            name += ":" + data[content:content + length].decode("utf-8", errors="replace")
        result[f"{index}:{name}"] = {"size": size, "sha256": digest(data[start:start + size])}
        offset, index = start + size, index + 1
    return result


def compare(left, right, roots):
    a, b = left.read_bytes(), right.read_bytes()
    result = {"equal": a == b, "left": {"size": len(a), "sha256": digest(a)},
              "right": {"size": len(b), "sha256": digest(b)}}
    # Exact roots only. Do not confuse a root with a sibling sharing its prefix.
    result["workspace_path_leaks"] = []
    for side, data in (("left", a), ("right", b)):
        for root in roots:
            token = os.fsencode(root)
            for match in re.finditer(re.escape(token), data):
                end = match.end()
                if end == len(data) or data[end] in b"/\\\x00\n\r\t :\"'":
                    result["workspace_path_leaks"].append({"side": side, "root": str(root), "offset": match.start()})
    if a != b:
        result["first_difference"] = next((i for i, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))
        sections = None
        if a.startswith(b"\x7fELF") and b.startswith(b"\x7fELF"):
            sections = elf_sections(left), elf_sections(right)
        elif a.startswith(b"\x00asm") and b.startswith(b"\x00asm"):
            sections = wasm_sections(a), wasm_sections(b)
        if sections:
            x, y = sections
            result["different_sections"] = {key: {"left": x.get(key), "right": y.get(key)}
                                            for key in sorted(x.keys() | y.keys()) if x.get(key) != y.get(key)}
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True, type=Path, help="new directory for paired roots, logs and report")
    parser.add_argument("--browser-pkg", type=Path, default=ROOT / "crates/wasm/example/pkg")
    parser.add_argument("--toolchain", default="1.96.0", help="production Rust toolchain; never installed by this check")
    parser.add_argument("--cc", default=os.environ.get("CC", "cc"))
    args = parser.parse_args()
    output = args.output.resolve()
    if output.exists():
        parser.error("--output must not exist; prior evidence is never replaced")
    pkg = args.browser_pkg.resolve()
    for name in ("terminal_engine_wasm.js", "terminal_engine_wasm_bg.wasm"):
        if not (pkg / name).is_file():
            parser.error(f"missing real wasm-bindgen output: {pkg / name}; build it separately before this check")
    env = os.environ.copy()
    # Match the controlled release compiler environment without changing defaults.
    for name in list(env):
        if name in {"RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_BUILD_RUSTFLAGS", "CARGO_BUILD_TARGET", "DOCS_RS", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "CARGO_BUILD_RUSTC_WRAPPER"} or name.startswith(("CARGO_PROFILE_", "CARGO_TARGET_")):
            env.pop(name)
    rustc = subprocess.check_output(["rustup", "which", "--toolchain", args.toolchain, "rustc"], text=True).strip()
    env.update(PATH=str(Path(rustc).parent) + os.pathsep + env["PATH"],
               RUSTC=rustc, CARGO_BUILD_RUSTC=rustc, RUSTUP_TOOLCHAIN=args.toolchain, LC_ALL="C")
    version = subprocess.check_output([rustc, "-vV"], env=env, text=True)
    host = next(line.removeprefix("host: ") for line in version.splitlines() if line.startswith("host: "))
    if not host.endswith("-linux-gnu"):
        parser.error("this focused check currently compares GNU/Linux ELF and wasm32 artifacts")
    cc = shlex.split(args.cc)
    if not cc:
        parser.error("--cc requires a compiler command")
    roots = (output / "short", output / "unequal-length-workspace" / "nested-root")
    output.mkdir(parents=True)
    for workspace in roots:
        prepare(workspace, pkg)
    pairs = [build(workspace, host, env, cc) for workspace in roots]
    report = {
        "scope": "Dependency-free generated-input probes; not full product or release determinism",
        "rustc": version, "cc": cc,
        "inputs": {str(path.relative_to(ROOT)): digest(path.read_bytes()) for path in (
            ROOT / "crates/native/libghostty-vt-sys/src/bindings.rs",
            ROOT / "crates/native/libghostty-vt-sys/src/layouts.rs", ROOT / "crates/c/schema.json")},
        "browser_payloads": {name: digest((pkg / name).read_bytes()) for name in (
            "terminal_engine_wasm.js", "terminal_engine_wasm_bg.wasm")},
        "artifacts": {name: compare(left, pairs[1][name], roots) for name, left in pairs[0].items()},
    }
    path = output / "report.json"
    path.write_text(json.dumps(report, indent=2) + "\n")
    for name, result in report["artifacts"].items():
        print(f"{name}: {'identical' if result['equal'] else 'DIFFERENT'}, {len(result['workspace_path_leaks'])} workspace path leaks")
    print(f"Scoped comparison report: {path}")
    return int(any(not item["equal"] or item["workspace_path_leaks"] for item in report["artifacts"].values()))


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, subprocess.CalledProcessError, ValueError) as error:
        sys.exit(f"Paired build failed: {error}; inspect the output directory's build.log files")
