#!/usr/bin/env python3
"""Compare real generated native clients and the installed Node SDK on one PTY fixture.

Example (reuse a release library and the repository-local Kotlin toolchain):
  python3 crates/bindings/conformance/run.py --languages python swift kotlin \
      --library target/bindings/python/libterminal_engine_bindings.so

Add node to --languages with --node-package pointing to an installed @terminal-engine/node.
"""
import argparse
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[3]
BINDINGS = ROOT / "crates/bindings"


def execute(command, environment, timeout):
    print("+ " + shlex.join(map(str, command)), file=sys.stderr, flush=True)
    result = subprocess.run(
        list(map(str, command)), cwd=ROOT, env=environment, text=True,
        encoding="utf-8", stdout=subprocess.PIPE, stderr=None, timeout=timeout,
    )
    if result.returncode:
        print(result.stdout, file=sys.stderr, end="")
        raise SystemExit(result.returncode)
    return result.stdout


def fixture_expectations(path):
    settings, vectors = {}, []
    for line in path.read_text(encoding="utf-8").splitlines():
        fields = line.split("\t")
        if fields[0] == "vector":
            _, identifier, text, code = fields
            vectors.append((identifier, text, int(code)))
        else:
            name, value = fields
            settings[name] = value
    if settings["schema"] != "1" or not vectors:
        raise ValueError("unsupported or empty conformance fixture")
    return [dict(
        id=identifier, received=settings["typedPrefix"] + settings["paste"] + text,
        exitCode=code, columns=int(settings["resizedColumns"]), rows=int(settings["resizedRows"]),
        receiptStart=len((settings["typedPrefix"] + settings["paste"]).encode("utf-8")),
        receiptBytes=len(text.encode("utf-8")), keyBytes=1, deliveredBytes=len(text.encode("utf-8")),
        errors=["invalid_condition", "stale_revision", "closed"],
    ) for identifier, text, code in vectors]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--languages", nargs="+", choices=("python", "swift", "kotlin", "node"),
                        default=["python", "swift", "kotlin"])
    parser.add_argument("--fixture", type=Path, default=Path(__file__).with_name("local-pty.tsv"))
    parser.add_argument("--library", type=Path, help="reuse an existing native SDK library")
    parser.add_argument("--out-dir", type=Path, default=ROOT / "target/conformance")
    parser.add_argument("--node-command", default="node crates/bindings/typescript/tests/conformance.cjs",
                        help="command for the installed generated Node adapter; no shell evaluation")
    parser.add_argument("--node-package", type=Path, help="installed @terminal-engine/node package directory")
    parser.add_argument("--receipt", type=Path, help="write the compared per-language results as JSON")
    parser.add_argument("--timeout", type=float, default=180, help="per-command deadline in seconds")
    args = parser.parse_args()
    fixture = args.fixture.resolve()
    expected = fixture_expectations(fixture)
    environment = os.environ.copy()
    environment["TERMINAL_ENGINE_CONFORMANCE_FIXTURE"] = str(fixture)
    if args.node_package:
        environment["TERMINAL_ENGINE_NODE_PACKAGE"] = str(args.node_package.resolve())
    environment.setdefault("PYTHON", sys.executable)
    environment.setdefault("CARGO_TARGET_DIR", str(ROOT / "target/graphics"))
    archive = ROOT / "target/sources/ghostty.tar.gz"
    dependencies = ROOT / "target/sources/deps"
    if archive.is_file() and not environment.get("GHOSTTY_SOURCE_DIR"):
        environment.setdefault("GHOSTTY_SOURCE_ARCHIVE", str(archive))
    if dependencies.is_dir():
        environment.setdefault("GHOSTTY_ZIG_SYSTEM_DIR", str(dependencies))
    # Use local toolchains only when callers have not selected their own tools.
    toolchain = ROOT / "target/native-language-toolchain"
    if "kotlin" in args.languages and toolchain.is_dir():
        environment.setdefault("JAVA_HOME", str(toolchain / "jdk"))
        environment.setdefault("JNA_JAR", str(toolchain / "downloads/jna-5.18.1.jar"))
        environment["PATH"] = os.pathsep.join([
            str(toolchain / "kotlinc/bin"), str(Path(environment["JAVA_HOME"]) / "bin"),
            environment.get("PATH", ""),
        ])
    native = [language for language in args.languages if language != "node"]
    generated = args.out_dir.resolve()
    library = args.library.resolve() if args.library else None
    if native:
        command = [BINDINGS / "generate-bindings.sh", "--out-dir", generated]
        if library:
            command.extend(["--library", library])
        generated = Path(execute(command + native, environment, args.timeout).strip())
        if library is None:
            extension = "dylib" if sys.platform == "darwin" else "so"
            library = generated / native[0] / f"libterminal_engine_bindings.{extension}"
    results = {}
    for language in args.languages:
        if language == "python":
            client_environment = environment.copy()
            client_environment["PYTHONPATH"] = os.pathsep.join(filter(None, [
                str(generated / "python"), environment.get("PYTHONPATH", ""),
            ]))
            output = execute([environment["PYTHON"], BINDINGS / "python/conformance.py"],
                             client_environment, args.timeout)
        elif language == "node":
            output = execute(shlex.split(args.node_command), environment, args.timeout)
        else:
            output = execute([BINDINGS / "run-language-proof.sh", language,
                              "--library", library, "--out-dir", generated], environment, args.timeout)
        markers = [line.removeprefix("CONFORMANCE_JSON=") for line in output.splitlines()
                   if line.startswith("CONFORMANCE_JSON=")]
        if len(markers) != 1:
            raise AssertionError(f"{language}: expected one conformance result, got {output!r}")
        actual = json.loads(markers[0])
        if actual != expected:
            raise AssertionError(f"{language}: {actual!r} != {expected!r}")
        results[language] = actual
        print(f"{language}: {len(actual)} shared local-PTY vectors passed", file=sys.stderr)
    report = dict(schema=1, fixture=str(fixture), languages=list(results), results=results, status="passed")
    if args.receipt:
        args.receipt.parent.mkdir(parents=True, exist_ok=True)
        args.receipt.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(dict(status="passed", languages=list(results), vectors=[item["id"] for item in expected])))


if __name__ == "__main__":
    main()
