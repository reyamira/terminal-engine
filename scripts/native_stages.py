#!/usr/bin/env python3
"""Run one producer or check of the native SDK graph. Gihon starts this program in the private tree of a product.

scripts/gihon_native_inputs.py declares the stages, their inputs and their order. Nothing here selects or schedules work.
GIHON_DEP_NAME holds the exact output of another product. Only `compile` runs Rust or reads the Cargo cache.
"""

import argparse
import contextlib
import fcntl
import json
import os
from pathlib import Path
import re
import resource
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import native_package
from package_files import ROOT

LIBRARY = "libterminal_engine_interop.so.1"
HEADER = ROOT / "crates/c/terminal-engine-interop.h"
C, BINDINGS, SCRIPTS = ROOT / "crates/c", ROOT / "crates/bindings", ROOT / "scripts"
BASELINE_TOOL = SCRIPTS / "native-sdk-baseline.py"
# A consumer of the Node package sees these programs and no compiler.
NODE_RUNTIME = ("node", "npm", "bash", "dirname", "mktemp", "rm", "find", "sort", "xargs", "sha256sum", "install",
                "mv", "cmp", "diff", "mkdir", "stty", "mkfifo", "cat", "head", "tr", "yes")
# A fresh client first runs with the library that its own package installed.
INSTALLED_RUN = {"kotlin": ["--embedded"], "swift": [], "typescript": ["--bundled"]}
DEADLINE = 300  # Seconds for one package, client build, check or replay, including all its processes.


def run(*command, **options):
    subprocess.run(list(map(str, command)), check=True, stdin=subprocess.DEVNULL, **options)


def python(script, *arguments, **options):
    run(sys.executable, "-I", "-B", script, *arguments, **options)


def dependency(name):
    return Path(os.environ[f"GIHON_DEP_{name}"])


def product():
    """Return the output path of this product: a new file, or an existing directory for several files."""
    return Path(os.environ["GIHON_OUTPUT"])


def pack(directory, archive):
    """Keep a tree with its links and executable bits in one file, without this host's owners or times."""
    def normalize(info):
        info.uid = info.gid = info.mtime = 0
        info.uname = info.gname = ""
        return info

    with tarfile.open(archive, "w", format=tarfile.PAX_FORMAT) as tar:
        for path in sorted(directory.rglob("*")):
            tar.add(path, path.relative_to(directory), recursive=False, filter=normalize)


def unpack(archive, directory):
    directory.mkdir(parents=True, exist_ok=True)
    with tarfile.open(archive) as tar:
        tar.extractall(directory, filter="data")
    return directory


def installed_sdk(work):
    """Install the C archive as a user does, and check every file of it."""
    root = unpack(dependency("c"), work / "archive")
    sdk, = root.iterdir()
    run("sha256sum", "--check", "--quiet", "SHA256SUMS", cwd=sdk)
    return sdk


def record(sdk):
    return json.loads((sdk / "BUILD.json").read_text())


def named_package(language, sdk, directory):
    """Give a package product the file name that its installers and validators require."""
    from native_distributions import package_name, wheel_name
    build = record(sdk)
    name = wheel_name(build) if language == "python" else package_name(language, build["version"])
    directory.mkdir(parents=True, exist_ok=True)
    return Path(shutil.copyfile(dependency(language), directory / name))


def fixtures():
    """Return the environment of the client runs, with the compiled fixture programs."""
    compiled = dependency("compiled")
    for name in ("remote_python", "terminal-engine-device"):
        (compiled / name).chmod(0o755)
    return {**os.environ, "PYTHON": sys.executable, "REMOTE_FIXTURE": str(compiled / "remote_python"),
            "DEVICE_BIN": str(compiled / "terminal-engine-device"),
            "DEVICE_FIXTURE": str(SCRIPTS / "native-device-fixture.py")}


def compile_native(_args, work):
    """Compile the library, a later compatible library for replacement checks, the fixtures and the decoder tests."""
    output = product()
    library, schema = output / LIBRARY, output / "schema.json"
    build = ("bash", C / "build-library.sh", "release", "directory")
    run(*build, library)
    python(C / "schema.py", "dump", library, schema, "--features", "directory")
    contract = json.loads((C / "schema.json").read_text())
    methods = {(method["owner"], method["name"]) for method in contract["methods"]}
    # ABI 1.2 started with these counts. Later additions can only increase them.
    if len(methods) != len(contract["methods"]) or len(methods) < 148 or len(contract["types"]) < 107:
        raise ValueError("Incomplete or duplicate SDK declarations")
    if json.loads(schema.read_text()) != contract:
        raise ValueError("The compiled SDK does not have the full contract")
    # This tree has no Git data, so the record names no commit. The C package adds it.
    native_package.prepare(library, work / "record")
    pack(work / "record", output / "record.tar")

    # Simulate a later compatible SDK: other code generation, a newer ABI minor and more declarations.
    # Today's clients must accept it, or their baseline is useless.
    later, later_schema = output / "next.so.1", output / "next-schema.json"
    run(*build, later, env={**os.environ, "TE_SDK_COMPAT_BUILD": "1"})
    shutil.copyfile(schema, later_schema)
    python(C / "contract/next-sdk.py", later_schema)
    python(C / "schema.py", "check", later, later_schema, "--baseline", schema)

    cargo = ("bash", SCRIPTS / "native-build-env.sh", "--cargo", ROOT, "cargo")
    options = ("--offline", "--locked", "--release", "--manifest-path", C / "Cargo.toml", "--features", "directory")
    run(*cargo, "build", *options, "-p", "terminal-engine-c", "-p", "terminal-engine-bindings",
        "-p", "terminal-engine-remote", "--example", "remote_python", "--bin", "terminal-engine-device")
    release = Path(os.environ["CARGO_TARGET_DIR"], "release")
    programs = {"remote_python": release / "examples/remote_python",
                "terminal-engine-device": release / "terminal-engine-device",
                "decoder-properties": test_program(cargo, options)}
    for name, program in programs.items():
        shutil.copyfile(program, output / name)
        run("strip", "--strip-debug", output / name)


def test_program(cargo, options):
    """Compile the unit tests of the C library and return their program."""
    command = [*map(str, cargo), "test", "--lib", "--no-run", *map(str, options),
               "--message-format=json-render-diagnostics"]
    events = map(json.loads, subprocess.check_output(command, stdin=subprocess.DEVNULL, text=True).splitlines())
    programs = {event["executable"] for event in events if event["reason"] == "compiler-artifact"
                and event["target"]["name"] == "terminal_engine_interop" and event.get("executable")}
    if len(programs) != 1:
        raise ValueError("Expected one test program of the C library")
    return Path(programs.pop())


def kotlin_classes(_args, work):
    run("bash", BINDINGS / "package-native.sh", "kotlin", "--compile-classes", work / "classes", "--directory",
        "--library", dependency("compiled") / LIBRARY, "--out-dir", work / "generated")
    pack(work / "classes", product())


def node_dependencies(_args, work):
    """Keep the npm archives of the build dependencies and of everything that they need."""
    project, archives = work / "project", work / "npm"
    project.mkdir()
    archives.mkdir()
    shutil.copyfile(BINDINGS / "typescript/package.json", project / "package.json")
    run("npm", "install", "--prefer-offline", "--ignore-scripts", "--no-audit", "--no-fund", "--package-lock=false",
        "--prefix", project)
    packages = subprocess.check_output(["npm", "list", "--all", "--parseable", "--prefix", project], text=True)
    for package in packages.splitlines():
        if Path(package) != project:
            run("npm", "pack", "--ignore-scripts", "--pack-destination", archives, package)
    pack(archives, product())


def typescript_compiled(_args, work):
    prefix, compiled = work / "sdk", dependency("compiled")
    for directory in ("include", "lib"):
        (prefix / directory).mkdir(parents=True)
    unpack(compiled / "record.tar", prefix)
    shutil.copyfile(HEADER, prefix / "include" / HEADER.name)
    shutil.copyfile(compiled / LIBRARY, prefix / "lib" / LIBRARY)
    shutil.copyfile(compiled / "schema.json", prefix / "schema.json")
    output = work / "output"
    output.mkdir()
    run("bash", BINDINGS / "typescript/package.sh", "--compile-only", prefix, output,
        env={**os.environ, "TE_NODE_DEPENDENCIES": str(unpack(dependency("node_dependencies"), work / "npm"))})
    pack(output / "package/dist", product() / "dist.tar")
    shutil.copyfile(output / "package/native/bridge.node", product() / "bridge.node")


def package(args, work):
    """Run the normal producer of one package. It leaves one package, and can add checksums and directories."""
    language, output = args.language, work / "packages"
    output.mkdir()
    if language == "c":
        run("bash", C / "package.sh", "--compiled", dependency("compiled"), "--commit", os.environ["GIHON_COMMIT"],
            "--dirty", os.environ["GIHON_SETTING_source_dirty"], "--out-dir", output)
    else:
        sdk = installed_sdk(work)
        library = sdk / "lib" / LIBRARY
        if language == "csharp":
            run("bash", BINDINGS / "csharp/package.sh", sdk, output)
        elif language == "go":
            python(BINDINGS / "go/package.py", sdk, output)
        elif language == "kotlin":
            classes = unpack(dependency("kotlin_classes"), work / "classes")
            run("bash", BINDINGS / "package-native.sh", "kotlin", "--classes", classes, "--directory",
                "--library", library, "--out-dir", output)
        elif language == "python":
            # The client check installs and exercises this wheel. Do not repeat that here.
            run("bash", BINDINGS / "package-python.sh", "--skip-verification", "--directory",
                "--library", library, "--out-dir", work / "generated", "--wheel-dir", output)
        elif language == "swift":
            run("bash", BINDINGS / "package-native.sh", "swift", "--skip-build", "--directory",
                "--library", library, "--out-dir", output)
        else:
            compiled = dependency("typescript_compiled")
            unpack(compiled / "dist.tar", compiled / "dist")
            run("bash", BINDINGS / "typescript/package.sh", "--bundle", "--compiled", compiled, sdk, output)
    packages = [path for path in output.iterdir() if path.is_file() and path.suffix != ".sha256"]
    if len(packages) != 1:
        raise ValueError(f"Expected exactly one package, found {len(packages)}")
    shutil.move(packages[0], product())


def client(args, work):
    """Install the exact package outside the checkout and compile its consumer. Keep the sealed consumer."""
    language, sdk, output = args.language, installed_sdk(work), work / "client"
    output.mkdir()
    # The `privacy` check certifies these library bytes. The clients then scan only their other files.
    environment = {**os.environ, "PYTHON": sys.executable,
                   "TE_SDK_VERIFIED_LIBRARY_SHA256": record(sdk)["target"]["library_sha256"]}
    source = C if language == "c" else BINDINGS / language
    packages = [] if language == "c" else [named_package(language, sdk, work / "package")]
    if language == "typescript":
        environment["TE_NODE_DEPENDENCIES"] = str(unpack(dependency("node_dependencies"), work / "npm"))
    run("bash", source / "client.sh", sdk, output, *packages, env=environment)
    pack(output / "client", product())


def check(args, work):
    """Run a compiled client with its own package, then with the current library and a later compatible one."""
    language, sdk, environment = args.language, installed_sdk(work), fixtures()
    consumer = unpack(dependency(f"client_{language}"), work / "client")
    later = work / "next"
    (later / "lib").mkdir(parents=True)
    shutil.copyfile(dependency("compiled") / "next.so.1", later / "lib" / LIBRARY)
    shutil.copyfile(dependency("compiled") / "next-schema.json", later / "schema.json")
    if language == "python":
        python(BINDINGS / "python/verify-wheel.py", named_package(language, sdk, work / "package"),
               "--remote-proof", environment["REMOTE_FIXTURE"], "--device-proof", environment["DEVICE_BIN"],
               env={**environment, "LC_ALL": "C", "TZ": "UTC", "PYTHONHASHSEED": "0"})
    if language == "typescript":
        runtime = work / "runtime"
        runtime.mkdir()
        for tool in NODE_RUNTIME:
            (runtime / tool).symlink_to(shutil.which(tool))
        environment["PATH"] = str(runtime)
    if language in INSTALLED_RUN:
        scratch = work / "scratch"
        scratch.mkdir()
        clean = {name: value for name, value in environment.items() if name not in (
            "LD_LIBRARY_PATH", "LD_PRELOAD", "PYTHONPATH", "PYTHONHOME", "TERMINAL_ENGINE_LIBRARY",
            "TERMINAL_ENGINE_SDK_PREFIX", "JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS", "JDK_JAVA_OPTIONS", "CLASSPATH")}
        run("bash", consumer / "replay.sh", *INSTALLED_RUN[language], cwd=scratch, env=clean)
    run("bash", SCRIPTS / "replay-native-client.sh", consumer, sdk, later, env=environment)


def baseline_archive(role):
    return Path(os.environ[f"TE_SDK_BASELINE_{role.upper()}"])


def open_baseline(role, digest, destination, *selection):
    """Verify a preserved archive against the digest in this product's identity and extract it."""
    python(BASELINE_TOOL, "open", baseline_archive(role), destination, "--expected", digest, *selection,
           stdout=subprocess.DEVNULL)
    return destination / "terminal-engine-sdk-baseline"


def abi(args, work):
    """Check the archive's exports, header and proofs. With a baseline, also run its saved programs."""
    saved = []
    if args.role:
        tree = open_baseline(args.role, os.environ["GIHON_BASELINE"], work / "baseline", "--only", "sdk")
        saved = ["--baseline", tree / "sdk"]
    run("bash", C / "run-proof.sh", "--archive", dependency("c"), *saved)


def replay(args, work):
    """Run one preserved client, unchanged, with the current library. Nothing compiles here."""
    tree = open_baseline(args.role, os.environ["GIHON_BASELINE"], work / "baseline",
                         "--only", f"clients/{args.language}")
    run("bash", SCRIPTS / "replay-native-client.sh", tree / "clients" / args.language, installed_sdk(work),
        env=fixtures())


def privacy(_args, work):
    """Certify the canonical library that all packages and clients contain."""
    python(BASELINE_TOOL, "inspect-sdk", installed_sdk(work), work)


def stress(args, work):
    sanitized = {"TE_STRESS_SANITIZE": "1"} if args.sanitize else {}
    run("bash", C / "stress.sh", installed_sdk(work), "32" if args.sanitize else "10000",
        env={**os.environ, **sanitized})


def decoder(_args, _work):
    program = dependency("compiled") / "decoder-properties"
    program.chmod(0o755)
    result = subprocess.run([program, "sdk::properties"], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, text=True)
    print(result.stdout, end="")
    result.check_returncode()
    # A filter without a match also succeeds.
    if not re.search(r"^test result: ok\. [1-9][0-9]* passed", result.stdout, re.M):
        raise ValueError("No decoder property ran")


def reports(_args, work):
    """Record the runtime requirements and the bounded decoder properties of the packaged library."""
    library, output = installed_sdk(work) / "lib" / LIBRARY, product()
    python(SCRIPTS / "report-native-runtime.py", library, output / "runtime.json")
    decode = ("bash", C / "decoder/run.sh", "--library", library, "--seed", "0x54454445434f4445", "--rounds", "32")
    run(*decode, "--report", output / "decoder-report.json")
    run(*decode, "--sanitize", "--report", output / "decoder-sanitized-report.json")


def upgrades(args, work):
    """Validate the complete preserved baselines and record which releases this candidate must stay compatible with."""
    trees, policy = {}, []
    for role in ("saved", "first", "latest"):
        digest = getattr(args, role)
        if not digest:
            continue
        if digest not in trees:
            trees[digest] = open_baseline(role, digest, work / role)
        if role != "saved":
            policy += [f"--{role}", trees[digest]]
    policy += [f"--{name}" for name in ("required", "bootstrap") if getattr(args, name)]
    python(BASELINE_TOOL, "upgrade-policy", installed_sdk(work), product(), *policy)


def baseline(_args, work):
    """Save the SDK, its exact packages and its compiled clients for later releases."""
    from native_distributions import LANGUAGES
    from products import CLIENTS
    sdk, checks = installed_sdk(work), work / "checks"
    for language in CLIENTS:
        consumer = unpack(dependency(f"client_{language}"), checks / language / "client")
        # Every replay installs its library here first. The archive keeps only the empty directory.
        (consumer / "lib").mkdir(exist_ok=True)
        shutil.copyfile(sdk / "lib" / LIBRARY, consumer / "lib" / LIBRARY)
        if language in LANGUAGES:
            named_package(language, sdk, checks / language / "packages")
    native_package.write_checksum(named_package("python", sdk, checks / "python/wheels"))
    shutil.copyfile(dependency("upgrades"), checks / "upgrade-baselines.json")
    python(BASELINE_TOOL, "save", sdk, checks, product() / "baseline.tar.gz", *CLIENTS)


def usage(name, started):
    """Report the cost of this producer. CPU includes finished children. RSS is a process maximum, not a sum."""
    used = resource.getrusage(resource.RUSAGE_CHILDREN)
    wall = os.times().elapsed - started
    return (f"PROFILE phase={name} wall_s={wall:.1f} user_s={used.ru_utime:.1f} sys_s={used.ru_stime:.1f} "
            f"max_rss_kb={used.ru_maxrss}")


@contextlib.contextmanager
def grouped_log(name):
    """Print the output of this producer in one piece, because others run at the same time."""
    terminal, started, result = os.dup(2), os.times().elapsed, "FAIL"
    with tempfile.TemporaryFile() as log:
        sys.stdout.flush()
        sys.stderr.flush()
        os.dup2(log.fileno(), 1)
        os.dup2(log.fileno(), 2)
        try:
            yield
            result = "PASS"
        finally:
            sys.stdout.flush()
            sys.stderr.flush()
            os.dup2(terminal, 1)
            os.dup2(terminal, 2)
            log.seek(0)
            with open(os.environ["TE_NATIVE_LOG_LOCK"], "a") as lock, os.fdopen(terminal, "wb") as stream:
                fcntl.flock(lock, fcntl.LOCK_EX)
                stream.write(f"--- {name}\n".encode())
                shutil.copyfileobj(log, stream)
                stream.write(f"{result} {name}\n{usage(name, started)}\n".encode())


def stop(number, _frame):
    raise SystemExit(128 + number)


def expire(_number, _frame):
    """End the process group that Gihon made for this producer. Its own children cannot outlive the deadline."""
    print(f"The producer did not finish within {DEADLINE} seconds.", file=sys.stderr)
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    signal.signal(signal.SIGALRM, lambda *_: os.killpg(0, signal.SIGKILL))
    signal.alarm(10)
    os.killpg(0, signal.SIGTERM)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="stage", required=True)
    languages = {package: ("c", "csharp", "go", "kotlin", "python", "swift", "typescript")}
    languages[client] = languages[check] = languages[package]
    for name, action in (("compile", compile_native), ("kotlin-classes", kotlin_classes),
                         ("node-dependencies", node_dependencies), ("typescript-compiled", typescript_compiled),
                         ("package", package), ("client", client), ("check", check), ("privacy", privacy),
                         ("decoder", decoder), ("reports", reports), ("baseline", baseline)):
        command = commands.add_parser(name)
        command.set_defaults(action=action)
        if action in languages:
            command.add_argument("language", choices=languages[action])
    command = commands.add_parser("abi")
    command.set_defaults(action=abi)
    command.add_argument("role", nargs="?")
    command = commands.add_parser("replay")
    command.set_defaults(action=replay)
    command.add_argument("role")
    command.add_argument("language", choices=languages[package])
    command = commands.add_parser("stress")
    command.set_defaults(action=stress)
    command.add_argument("--sanitize", action="store_true")
    command = commands.add_parser("upgrades")
    command.set_defaults(action=upgrades)
    for role in ("saved", "first", "latest"):
        command.add_argument(f"--{role}", metavar="SHA256")
    for name in ("required", "bootstrap"):
        command.add_argument(f"--{name}", action="store_true")
    args = parser.parse_args()
    if os.getpgrp() != os.getpid():
        parser.error("Gihon starts this program in its own process group")
    os.umask(0o022)
    for number in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
        signal.signal(number, stop)
    name = " ".join(sys.argv[1:3]) if len(sys.argv) > 2 else args.stage
    try:
        if args.action is compile_native:
            # Compiler flags contain TMPDIR, so keep Gihon's stable directory. Show the progress of this long build.
            os.environ["LC_ALL"] = "C"
            # The commit time must not reach compiled files. TE_NATIVE_BUILD_EPOCH replaces it for the build.
            os.environ.pop("SOURCE_DATE_EPOCH", None)
            started = os.times().elapsed
            with tempfile.TemporaryDirectory(prefix="terminal-engine-") as temporary:
                compile_native(args, Path(temporary))
            print(usage("compile", started), file=sys.stderr)
            return
        # Clients create sockets with short paths here, and no caller setting comes from a home directory.
        os.environ["TMPDIR"] = tempfile.tempdir = os.environ["TE_NATIVE_SCRATCH"]
        with grouped_log(name), tempfile.TemporaryDirectory(prefix="te-") as temporary:
            work = Path(temporary).resolve()
            (work / "home").mkdir()
            os.environ["HOME"] = str(work / "home")
            if args.action in (package, kotlin_classes, typescript_compiled):
                os.environ["LC_ALL"] = "C"
            signal.signal(signal.SIGALRM, expire)
            if args.action in (package, kotlin_classes, typescript_compiled, client, check, replay):
                signal.alarm(DEADLINE)
            try:
                args.action(args, work)
            finally:
                signal.alarm(0)
    except (OSError, ValueError, KeyError, tarfile.TarError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Native stage {name} failed: {error}\n")


if __name__ == "__main__":
    main()
