#!/usr/bin/env python3
"""Run one producer or check of the native SDK graph. Gihon starts this program in the private tree of a product.

scripts/gihon_native_inputs.py declares the stages, their inputs and their order. Nothing here selects or schedules work.
GIHON_DEP_NAME holds the exact output of another product. native_compile.py runs Rust. No stage here does.
"""

import argparse
import contextlib
import fcntl
import filecmp
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import native_package
from native_compile import C, LIBRARY, SCRIPTS, pack, product, python, run, unwind_on_signals, usage
from package_files import ROOT

HEADER = ROOT / "crates/c/terminal-engine-interop.h"
BINDINGS = ROOT / "crates/bindings"
BASELINE_TOOL = SCRIPTS / "native-sdk-baseline.py"
# A consumer of the Node package sees these programs and no compiler.
NODE_RUNTIME = ("node", "npm", "bash", "dirname", "mktemp", "rm", "find", "sort", "xargs", "sha256sum", "install",
                "mv", "cmp", "diff", "mkdir", "stty", "mkfifo", "cat", "head", "tr", "yes")
# A fresh client first runs with the library that its own package installed.
INSTALLED_RUN = {"kotlin": ["--embedded"], "swift": [], "typescript": ["--bundled"]}
DEADLINE = 300  # Seconds for one package, client build, check or replay, including all its processes.


def dependency(name):
    return Path(os.environ[f"GIHON_DEP_{name}"])


def unpack(archive, directory):
    directory.mkdir(parents=True, exist_ok=True)
    with tarfile.open(archive) as tar:
        tar.extractall(directory, filter="data")
    return directory


def installed_sdk(work, package="payload_c"):
    """Install the C archive as a user does, and check every file of it."""
    root = unpack(dependency(package), work / "archive")
    sdk, = root.iterdir()
    run("sha256sum", "--check", "--quiet", "SHA256SUMS", cwd=sdk)
    return sdk


def record(sdk):
    return json.loads((sdk / "BUILD.json").read_text())


def named_package(language, package, build, directory):
    """Give a package product the file name that its installers and validators require."""
    from native_distributions import package_format
    name, _read, _validate = package_format(language)
    directory.mkdir(parents=True, exist_ok=True)
    return Path(shutil.copyfile(dependency(package), directory / name(build)))


def fixtures():
    """Return the environment of the client runs, with the compiled fixture programs."""
    compiled = dependency("fixtures")
    for name in ("remote_python", "terminal-engine-device"):
        (compiled / name).chmod(0o755)
    return {**os.environ, "PYTHON": sys.executable, "REMOTE_FIXTURE": str(compiled / "remote_python"),
            "DEVICE_BIN": str(compiled / "terminal-engine-device"),
            "DEVICE_FIXTURE": str(SCRIPTS / "native-device-fixture.py")}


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
    import node_headers
    run("bash", BINDINGS / "typescript/package.sh", "--compile-only", prefix, output,
        env={**os.environ, "NODE_INCLUDE_DIR": str(node_headers.resolve(os.environ)),
             "TE_NODE_DEPENDENCIES": str(unpack(dependency("node_dependencies"), work / "npm"))})
    pack(output / "package/dist", product() / "dist.tar")
    shutil.copyfile(output / "package/native/bridge.node", product() / "bridge.node")


def package(args, work):
    """Run the normal producer of one package. It leaves one package, and can add checksums and directories.

    The build record names no commit yet, so this package and its checks stay valid after a new commit.
    """
    language, output = args.language, work / "packages"
    output.mkdir()
    if language == "c":
        run("bash", C / "package.sh", "--compiled", dependency("compiled"), "--out-dir", output)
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
    packages = [] if language == "c" else [
        named_package(language, f"payload_{language}", record(sdk), work / "package")]
    if language == "typescript":
        environment["TE_NODE_DEPENDENCIES"] = str(unpack(dependency("node_dependencies"), work / "npm"))
    run("bash", source / "client.sh", sdk, output, *packages, env=environment)
    pack(output / "client", product())


def client_environment(language, work):
    """Return the environment of a compiled client. A consumer of the Node package gets no compiler."""
    environment = fixtures()
    if language == "typescript":
        runtime = work / "runtime"
        runtime.mkdir()
        for tool in NODE_RUNTIME:
            (runtime / tool).symlink_to(shutil.which(tool))
        environment["PATH"] = str(runtime)
    return environment


def run_installed(language, consumer, environment, work):
    """Run a compiled client with the library that its own package installed."""
    scratch = work / "scratch"
    scratch.mkdir()
    clean = {name: value for name, value in environment.items() if name not in (
        "LD_LIBRARY_PATH", "LD_PRELOAD", "PYTHONPATH", "PYTHONHOME", "TERMINAL_ENGINE_LIBRARY",
        "TERMINAL_ENGINE_SDK_PREFIX", "JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS", "JDK_JAVA_OPTIONS", "CLASSPATH")}
    run("bash", consumer / "replay.sh", *INSTALLED_RUN[language], cwd=scratch, env=clean)


def verify_wheel(wheel, environment, *options):
    python(BINDINGS / "python/verify-wheel.py", wheel, *options,
           env={**environment, "LC_ALL": "C", "TZ": "UTC", "PYTHONHASHSEED": "0"})


def check(args, work):
    """Run a compiled client with its own package, then with the current library and a later compatible one."""
    language, sdk, environment = args.language, installed_sdk(work), client_environment(args.language, work)
    consumer = unpack(dependency(f"client_{language}"), work / "client")
    later = work / "next"
    (later / "lib").mkdir(parents=True)
    shutil.copyfile(dependency("compatibility") / "next.so.1", later / "lib" / LIBRARY)
    shutil.copyfile(dependency("compatibility") / "next-schema.json", later / "schema.json")
    if language == "python":
        verify_wheel(named_package(language, "payload_python", record(sdk), work / "package"), environment,
                     "--remote-proof", environment["REMOTE_FIXTURE"], "--device-proof", environment["DEVICE_BIN"])
    if language in INSTALLED_RUN:
        run_installed(language, consumer, environment, work)
    run("bash", SCRIPTS / "replay-native-client.sh", consumer, sdk, later, env=environment)


def source_dirty():
    return os.environ["GIHON_SETTING_source_dirty"] == "true"


def assemble(args, _work):
    """Add the commit to one checked package. Only this step and its followers repeat for a new commit."""
    from native_provenance import assemble as add_commit
    add_commit(args.language, dependency(f"payload_{args.language}"), product(),
               os.environ["GIHON_COMMIT"], source_dirty())


def restore_package(package, version, consumer, work):
    """Restore the exact C# package with NuGet. The compiled client must contain its assembly."""
    project, packages = work / "restore", work / "nuget"
    project.mkdir()
    shutil.copyfile(BINDINGS / "csharp/proof/Proof.csproj", project / "Proof.csproj")
    # NuGet can restore only from this package.
    (project / "nuget.config").write_text(
        '<configuration><packageSources><clear />'
        f'<add key="terminal-engine" value="{package.parent}" /></packageSources></configuration>\n')
    run("dotnet", "restore", project / "Proof.csproj", "--configfile", project / "nuget.config",
        f"-p:TerminalEngineVersion={version}",
        env={**os.environ, "NUGET_PACKAGES": str(packages), "DOTNET_CLI_HOME": os.environ["HOME"],
             "MSBUILDDISABLENODEREUSE": "1", "NuGetAudit": "false"})
    installed, = (packages / "terminalengine").iterdir()
    restored, = installed.glob("*.nupkg")
    for expected, found in ((package, restored),
                            (installed / "lib/net10.0/TerminalEngine.dll", consumer / "TerminalEngine.dll")):
        if not filecmp.cmp(expected, found, shallow=False):
            raise ValueError(f"{found.name} differs from the exact release package")
    return installed


def embed_release(language, package, consumer, environment):
    """Install the exact release package in a Kotlin or Node.js client. These clients keep their package."""
    if language == "kotlin":
        shutil.copyfile(package, consumer / "terminal-engine.jar")
    else:
        shutil.rmtree(consumer / "node_modules")
        run("npm", "install", "--prefix", consumer, "--offline", "--ignore-scripts", "--no-audit", "--no-fund",
            "--no-save", "--package-lock=false", package, env=environment)


def install_release(language, package, build, consumer, work):
    """Install the exact release package as a user does. Return a directory with its library and the client's schema."""
    from products import DISTRIBUTIONS
    if language == "c":
        sdk = installed_sdk(work, "c")
        run(sdk / "bin/c-proof")
        run(sdk / "bin/sdk-proof", "--directory")
        return sdk
    if language == "python":
        verify_wheel(package, os.environ, "--install-only")
        shutil.unpack_archive(package, work / "installed", "zip")
        library = work / "installed/terminal_engine_bindings/libterminal_engine_bindings.so"
    elif language == "csharp":
        library = restore_package(package, build["version"], consumer, work) / DISTRIBUTIONS[language].library
    else:
        library = unpack(package, work / "installed") / DISTRIBUTIONS[language].library
    release = work / "release"
    (release / "lib").mkdir(parents=True)
    shutil.copyfile(library, release / "lib" / LIBRARY)
    shutil.copyfile(consumer / "schema.json", release / "schema.json")
    return release


def verify(args, work):
    """Prove that a release package is the checked package with only its commit added. Then install and use it.

    The comparison covers all code and the library, so the client that was compiled with the checked package can run.
    """
    from native_distributions import package_format, require_checked_payload
    language, environment = args.language, client_environment(args.language, work)
    _name, read_record, _validate = package_format(language)
    build = read_record(dependency(language))
    package = named_package(language, language, build, work / "package")
    require_checked_payload(language, package, dependency(f"payload_{language}"),
                            os.environ["GIHON_COMMIT"], source_dirty())
    consumer = unpack(dependency(f"client_{language}"), work / "client")
    if language in ("kotlin", "typescript"):
        embed_release(language, package, consumer, environment)
        run_installed(language, consumer, environment, work)
    else:
        run("bash", SCRIPTS / "replay-native-client.sh", consumer,
            install_release(language, package, build, consumer, work), env=environment)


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
    run("bash", C / "run-proof.sh", "--archive", dependency("payload_c"), *saved)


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
    program = dependency("fixtures") / "decoder-properties"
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
    python(BASELINE_TOOL, "upgrade-policy", installed_sdk(work, "c"), product(), *policy)


def routine(args, _work):
    """Report the exact packages whose installed and replacement clients passed, without producing an artifact."""
    from native_distributions import package_format
    packages = {}
    for language in args.languages:
        _name, read_record, _validate = package_format(language)
        package = dependency(language)
        packages[language] = {"sha256": native_package.sha256(package), "build": read_record(package)}
    print(json.dumps({"packages": packages}, sort_keys=True))


def baseline(_args, work):
    """Save the release SDK, its exact packages and the compiled clients for later releases."""
    from native_distributions import LANGUAGES
    from products import CLIENTS
    sdk, checks = installed_sdk(work, "c"), work / "checks"
    for language in CLIENTS:
        consumer = unpack(dependency(f"client_{language}"), checks / language / "client")
        # Every replay installs its library here first. The archive keeps only the empty directory.
        (consumer / "lib").mkdir(exist_ok=True)
        shutil.copyfile(sdk / "lib" / LIBRARY, consumer / "lib" / LIBRARY)
        if language in LANGUAGES:
            release = named_package(language, language, record(sdk), checks / language / "packages")
            # `verify` ran these clients with the same package.
            if language in ("kotlin", "typescript"):
                embed_release(language, release, consumer, os.environ)
    native_package.write_checksum(named_package("python", "python", record(sdk), checks / "python/wheels"))
    shutil.copyfile(dependency("upgrades"), checks / "upgrade-baselines.json")
    python(BASELINE_TOOL, "save", sdk, checks, product() / "baseline.tar.gz", *CLIENTS)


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
    for action in (client, check, assemble, verify):
        languages[action] = languages[package]
    for name, action in (("kotlin-classes", kotlin_classes),
                         ("node-dependencies", node_dependencies), ("typescript-compiled", typescript_compiled),
                         ("package", package), ("client", client), ("check", check), ("assemble", assemble),
                         ("verify", verify), ("privacy", privacy), ("decoder", decoder), ("reports", reports),
                         ("baseline", baseline)):
        command = commands.add_parser(name)
        command.set_defaults(action=action)
        if action in languages:
            command.add_argument("language", choices=languages[action])
    command = commands.add_parser("routine")
    command.set_defaults(action=routine)
    command.add_argument("languages", nargs="+", choices=languages[package])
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
    unwind_on_signals()
    # For example replay-latest-go. The digests of the baselines are not part of the name.
    name = "-".join(word.strip("-") for word in sys.argv[1:] if "=" not in word)
    # Clients create sockets below this directory, so its path must be short.
    tempfile.tempdir = os.environ["TE_NATIVE_SCRATCH"]
    try:
        # A stopped child can still write while this directory is removed.
        with grouped_log(name), tempfile.TemporaryDirectory(prefix="te-", ignore_cleanup_errors=True) as temporary:
            work = Path(temporary).resolve()
            # Children that end without their own cleanup leave their temporary files here.
            os.environ["TMPDIR"] = tempfile.tempdir = str(work)
            # No caller setting comes from a home directory.
            (work / "home").mkdir()
            os.environ["HOME"] = str(work / "home")
            if args.action in (package, kotlin_classes, typescript_compiled):
                os.environ["LC_ALL"] = "C"
            signal.signal(signal.SIGALRM, expire)
            if args.action in (package, kotlin_classes, typescript_compiled, client, check, replay, assemble, verify):
                signal.alarm(DEADLINE)
            try:
                args.action(args, work)
            finally:
                signal.alarm(0)
    except (OSError, ValueError, KeyError, tarfile.TarError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Native stage {name} failed: {error}\n")


if __name__ == "__main__":
    main()
