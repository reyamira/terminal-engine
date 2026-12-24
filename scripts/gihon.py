#!/usr/bin/env python3
"""Run the pinned public Gihon CLI. Source and executable pins do not approve a release.

Prepare the verified registry crate once with --prepare-crate. Builds never find a CLI on PATH.
"""

import argparse
import contextlib
import hashlib
import inspect
import json
import os
from pathlib import Path, PurePosixPath
import platform
import subprocess
import re
import shutil
import signal
import sys
import tempfile
import tarfile
import uuid

GIHON_CRATE_VERSION = "0.1.2"
GIHON_CRATE_SHA256 = "c98d9be906af6b6db57d518d10ccff70a922da280611a4873fc0d148cf85d3a4"
GIHON_RUST_VERSION = "1.96.0"


def native_target(system=None, machine=None):
    """Select only native hosts supported by the public bootstrap."""
    system, machine = system or platform.system(), (machine or platform.machine()).lower()
    architecture = {"x86_64": "x86_64", "amd64": "x86_64", "arm64": "aarch64", "aarch64": "aarch64"}.get(machine)
    suffix = {"Linux": "unknown-linux-gnu", "Darwin": "apple-darwin", "Windows": "pc-windows-msvc"}.get(system)
    if architecture is None or suffix is None:
        raise ValueError(f"Gihon has no pinned native bootstrap for {system} {machine}")
    return f"{architecture}-{suffix}"


GIHON_TARGET = native_target()
PROGRAM_NAME = "gihon.exe" if GIHON_TARGET.endswith("-windows-msvc") else "gihon"
STATIC = GIHON_TARGET.endswith("-linux-gnu")
ROOT = Path(__file__).resolve().parents[1]
PREPARED = (ROOT / "target/tools/gihon" / GIHON_CRATE_VERSION / GIHON_CRATE_SHA256
            / GIHON_RUST_VERSION / GIHON_TARGET)
BOOTSTRAP_IDENTITY = {"crate_version": GIHON_CRATE_VERSION, "crate_sha256": GIHON_CRATE_SHA256,
                      "rust_version": GIHON_RUST_VERSION}
# Gihon replaces this label with one digest of the declared tools.
TOOLCHAIN = "declared tools"
# All graphs of this process get this value. It never comes from the caller, because it permits the reuse of results
# that were built with unidentified files.
COMMAND_ID = uuid.uuid4().hex
# Gihon allows 15 seconds for producers; leave time for its own durable cleanup.
STOP_GRACE = 30
# A stalled registry cannot hold a runner indefinitely. The child owns the entire transfer deadline.
DOWNLOAD_TIMEOUT = 20
TOOLCHAIN_INSTALL_TIMEOUT = 60
DOWNLOAD_CRATE = """\
import http.client, pathlib, shutil, sys, urllib.error, urllib.request
for attempt in range(2):
    try:
        with urllib.request.urlopen(sys.argv[1], timeout=10) as response, open(sys.argv[2], "xb") as output:
            shutil.copyfileobj(response, output)
    except urllib.error.HTTPError as error:
        error.close()
        if attempt or not (error.code in (408, 429) or 500 <= error.code < 600):
            raise
    except (urllib.error.URLError, TimeoutError, ConnectionError, http.client.IncompleteRead):
        if attempt:
            raise
    else:
        break
    pathlib.Path(sys.argv[2]).unlink(missing_ok=True)
"""


def add_arguments(parser):
    parser.add_argument("--gihon", type=Path,
                        help=f"trusted Gihon {GIHON_CRATE_VERSION} program (default: TE_GIHON or prepared CLI)")
    parser.add_argument("--gihon-sha256",
                        help="independently trusted SHA-256 (default: TE_GIHON_SHA256 or prepared CLI record)")


def prepared_record():
    """Read the public source identity. The executable has its own independently checked digest."""
    record = json.loads((PREPARED / "trust.json").read_text())
    if not isinstance(record, dict) or any(record.get(key) != value for key, value in PREPARED_IDENTITY.items()):
        raise ValueError("The prepared Gihon record does not match the pinned public crate and build")
    return record


def program_selection(program=None, digest=None):
    """Resolve an explicit pair, an environment pair, or the locally prepared public crate."""
    if program is None and digest is None:
        program, digest = os.environ.get("TE_GIHON"), os.environ.get("TE_GIHON_SHA256")
    if program is None and digest is None:
        try:
            record = prepared_record()
        except FileNotFoundError:
            raise ValueError("Prepare Gihon with scripts/gihon.py --prepare-crate, "
                             "or supply --gihon and --gihon-sha256") from None
        program, digest = PREPARED / PROGRAM_NAME, record.get("sha256")
    if not program or not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{64}", digest):
        raise ValueError("Supply both a trusted Gihon path and its full lowercase SHA-256")
    return Path(program).absolute(), digest


def trusted_program(program=None, digest=None):
    """Return the selected path and pin after checking its bytes, including before container mounting."""
    program, digest = program_selection(program, digest)
    with program.open("rb") as stream:
        actual = hashlib.file_digest(stream, "sha256").hexdigest()
    if actual != digest:
        raise ValueError(f"Gihon is not the trusted program: expected SHA-256 {digest}, found {actual}")
    return program, digest


def verify_crate(archive):
    """Check source bytes before extraction or reuse from any cache."""
    with archive.open("rb") as stream:
        actual = hashlib.file_digest(stream, "sha256").hexdigest()
    if actual != GIHON_CRATE_SHA256:
        raise ValueError(f"Gihon crate SHA-256 mismatch: expected {GIHON_CRATE_SHA256}, found {actual}")


def unpack_crate(archive, directory):
    """Check the registry source pin before reading archive members or extracting any source."""
    verify_crate(archive)
    root = f"gihon-{GIHON_CRATE_VERSION}"
    with tarfile.open(archive, "r:gz") as package:
        for member in package.getmembers():
            path = PurePosixPath(member.name)
            if (path.is_absolute() or ".." in path.parts or not path.parts or path.parts[0] != root
                    or "\\" in member.name or ":" in member.name or not (member.isfile() or member.isdir())):
                raise ValueError(f"Unsafe Gihon crate member: {member.name}")
        package.extractall(directory, filter="data")
    source = directory / root
    if not (source / "Cargo.lock").is_file():
        raise ValueError("The pinned Gihon crate does not contain Cargo.lock")
    return source


def build_environment(target=None):
    """Keep consumer compiler flags, wrappers and target directories out of the bootstrap build."""
    excluded = {"RUSTFLAGS", "RUSTUP_TOOLCHAIN", "RUSTC", "RUSTDOC", "RUSTC_WRAPPER",
                "RUSTC_WORKSPACE_WRAPPER", "RUSTC_BOOTSTRAP", "CARGO_INCREMENTAL", "CARGO_ENCODED_RUSTFLAGS"}
    environment = {name: value for name, value in os.environ.items()
                   if name not in excluded and not name.startswith(("CARGO_PROFILE_", "CARGO_BUILD_", "CARGO_TARGET_"))}
    # The Linux program also runs in the release container. Darwin uses the system C runtime.
    if (target or GIHON_TARGET).endswith("-linux-gnu"):
        environment["RUSTFLAGS"] = "-C target-feature=+crt-static"
    return environment


def verify_request(request):
    """Require the same public source and compiler across hosts, not the same executable bytes."""
    if not isinstance(request, dict) or request.get("bootstrap") != BOOTSTRAP_IDENTITY:
        raise ValueError("The transferred Gihon plan does not match the pinned public bootstrap")


def crate_source(work):
    """Reuse verified local source, or allow one transient retry within one registry download deadline."""
    archive = work / "gihon.crate"
    cached = PREPARED.parent / "source.crate"
    cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    candidates = (cached, *sorted((cargo_home / "registry/cache").glob(
        f"*/gihon-{GIHON_CRATE_VERSION}.crate")))
    for candidate in candidates:
        try:
            verify_crate(candidate)
        except (OSError, ValueError):
            continue
        shutil.copyfile(candidate, archive)
        break
    else:
        url = f"https://static.crates.io/crates/gihon/gihon-{GIHON_CRATE_VERSION}.crate"
        try:
            subprocess.run([sys.executable, "-I", "-c", DOWNLOAD_CRATE, url, str(archive)],
                           stdin=subprocess.DEVNULL, timeout=DOWNLOAD_TIMEOUT, check=True)
        except (subprocess.TimeoutExpired, subprocess.CalledProcessError) as error:
            raise ValueError(f"Gihon source download failed within {DOWNLOAD_TIMEOUT} seconds. "
                             "Restore a verified prepared CLI or the pinned crate in Cargo's registry cache, "
                             "then run preparation again.") from error
        verify_crate(archive)
    # Preserve successful source acquisition even if the compiler installation or build later fails.
    temporary = cached.with_suffix(".crate.tmp")
    shutil.copyfile(archive, temporary)
    os.replace(temporary, cached)
    return archive


def build_crate(work):
    """Reuse or download checked source, then build the pinned public crate inside WORK."""
    source = unpack_crate(crate_source(work), work)
    environment = build_environment()
    environment |= {"CARGO_HTTP_TIMEOUT": str(DOWNLOAD_TIMEOUT), "CARGO_NET_RETRY": "1"}
    available = subprocess.run(["rustup", "run", GIHON_RUST_VERSION, "rustc", "--version"],
                               env=environment, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10)
    if available.returncode:
        try:
            subprocess.run(["rustup", "toolchain", "install", GIHON_RUST_VERSION,
                            "--profile", "minimal", "--no-self-update"], env=environment, check=True,
                           timeout=TOOLCHAIN_INSTALL_TIMEOUT)
        except subprocess.TimeoutExpired as error:
            raise ValueError(f"Gihon compiler installation exceeded {TOOLCHAIN_INSTALL_TIMEOUT} seconds. "
                             "Restore a verified prepared CLI or install the pinned Rust compiler before preparation.") from error
    install = work / "install"
    subprocess.run(["rustup", "run", GIHON_RUST_VERSION, "cargo", "install", "--path", source,
                    "--locked", "--target", GIHON_TARGET, "--target-dir", PREPARED / "build",
                    "--root", install], cwd=source, env=environment, check=True)
    return install / "bin" / PROGRAM_NAME


# Everything that decides the bytes of the prepared program: the pins, the host and the code of the build.
# The adapter and its support probe are not part of it, so their changes keep a prepared or cached program.
PREPARED_IDENTITY = {
    "schema": 4, **BOOTSTRAP_IDENTITY, "target": GIHON_TARGET, "static": STATIC,
    "recipe_sha256": hashlib.sha256("".join(map(inspect.getsource,
                                                (verify_crate, unpack_crate, build_environment, build_crate))).encode()).hexdigest()}
PREPARED_KEY = hashlib.sha256(json.dumps(PREPARED_IDENTITY, sort_keys=True).encode()).hexdigest()


def prepare_crate():
    """Reuse a checked public build offline, or build the checksum-pinned registry source.

    This proves the source, the build and the bytes, not support. Before use, the program must pass
    Gihon.require_support, which `Gihon.declare` and this command line run.
    """
    PREPARED.parent.mkdir(parents=True, exist_ok=True)
    with locked(PREPARED.parent / ".prepare.lock"):
        try:
            record = prepared_record()
            trusted_program(PREPARED / PROGRAM_NAME, record.get("sha256"))
        except (OSError, ValueError):
            pass
        else:
            return {"program": str(PREPARED / PROGRAM_NAME), **record}
        PREPARED.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="te-gihon-") as temporary:
            return publish_prepared(build_crate(Path(temporary)))


def publish_prepared(source):
    """Replace the local program and its trust record with the built CLI."""
    with tempfile.TemporaryDirectory(prefix="prepare-", dir=PREPARED) as temporary:
        work = Path(temporary)
        program = work / PROGRAM_NAME
        shutil.copyfile(source, program)
        program.chmod(0o700)
        with program.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        record = {**PREPARED_IDENTITY, "sha256": digest}
        trust = work / "trust.json"
        trust.write_text(json.dumps(record, indent=2) + "\n")
        os.replace(program, PREPARED / PROGRAM_NAME)
        os.replace(trust, PREPARED / "trust.json")
    return {"program": str(PREPARED / PROGRAM_NAME), **record}


def toml(value):
    if isinstance(value, dict):
        return "{" + ", ".join(f"{json.dumps(key)} = {toml(item)}" for key, item in value.items()) + "}"
    if isinstance(value, (list, tuple)):
        return "[" + ", ".join(map(toml, value)) + "]"
    return json.dumps(value, ensure_ascii=False)


def write_declarations(path, project, products):
    lines = [f"project = {toml(project)}"]
    for name, product in products.items():
        lines.append(f"[products.{name}]")
        lines += [f"{field} = {toml(value)}" for field, value in {"toolchain": TOOLCHAIN, **product}.items()]
    path.write_text("\n".join(lines) + "\n")


@contextlib.contextmanager
def locked(path):
    """Serialize the users of inputs or caches at a stable path. Yield the descriptor of the lock file."""
    with path.open("a+b") as lock:
        if os.name == "nt":
            import ctypes
            import msvcrt
            from ctypes import wintypes

            class Overlapped(ctypes.Structure):
                _fields_ = [("Internal", ctypes.c_size_t), ("InternalHigh", ctypes.c_size_t),
                            ("Offset", wintypes.DWORD), ("OffsetHigh", wintypes.DWORD), ("hEvent", wintypes.HANDLE)]

            kernel = ctypes.WinDLL("kernel32", use_last_error=True)
            acquire = kernel.LockFileEx
            release = kernel.UnlockFileEx
            acquire.argtypes = [wintypes.HANDLE, wintypes.DWORD, wintypes.DWORD,
                                wintypes.DWORD, wintypes.DWORD, ctypes.POINTER(Overlapped)]
            release.argtypes = [wintypes.HANDLE, wintypes.DWORD, wintypes.DWORD,
                                wintypes.DWORD, ctypes.POINTER(Overlapped)]
            acquire.restype = release.restype = wintypes.BOOL
            handle, overlapped = msvcrt.get_osfhandle(lock.fileno()), Overlapped()
            if not acquire(handle, 2, 0, 1, 0, ctypes.byref(overlapped)):
                raise ctypes.WinError(ctypes.get_last_error())
            try:
                yield lock.fileno()
            finally:
                if not release(handle, 0, 1, 0, ctypes.byref(overlapped)):
                    raise ctypes.WinError(ctypes.get_last_error())
        else:
            import fcntl
            fcntl.flock(lock, fcntl.LOCK_EX)
            yield lock.fileno()


@contextlib.contextmanager
def interruptible():
    """Unwind default termination signals so Gihon can stop its producer groups before Python exits."""
    handled = [number for name in ("SIGTERM", "SIGHUP") if (number := getattr(signal, name, None)) is not None
               and signal.getsignal(number) == signal.SIG_DFL]

    def stop(number, _frame):
        for item in handled:
            signal.signal(item, signal.SIG_IGN)
        raise SystemExit(128 + number)

    for number in handled:
        signal.signal(number, stop)
    try:
        yield
    finally:
        for number in handled:
            signal.signal(number, signal.SIG_DFL)


class Gihon:
    """One trusted Gihon program with the caller's store and a private working directory."""

    def __init__(self, project, program, digest, store, work, environment=None):
        program, digest = program_selection(program, digest)
        data = program.read_bytes()
        actual = hashlib.sha256(data).hexdigest()
        if actual != digest:
            raise ValueError(f"Gihon is not the trusted program: expected SHA-256 {digest}, found {actual}")
        # Run the checked bytes, not a path that can change after the check.
        self.work = work
        self.program = work / PROGRAM_NAME
        self.program.write_bytes(data)
        self.program.chmod(0o700)
        self.project = project
        self.commit = None
        self.store = store.absolute()
        self.config = work / "Gihon.toml"
        # Declared paths start here instead of beside the declarations. Isolated products need a stable
        # directory: the store keeps one private tree for each input root and product.
        self.input_root = None
        # Gihon and its producers keep these descriptors open, for example a lock that must outlive this process.
        self.pass_fds = ()
        self.supported = False
        # Tool probes and producers get only this environment. Name a setting that can change a product
        # in the product's `environment` field.
        runtime = {name: value for name, value in os.environ.items()
                   if os.name == "nt" and name.upper() in {"SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT",
                                                          "USERPROFILE", "APPDATA", "LOCALAPPDATA"}}
        self.environment = {**runtime, "PATH": os.environ["PATH"], "HOME": str(work), "TMPDIR": str(work),
                            **({"TEMP": str(work), "TMP": str(work)} if os.name == "nt" else {}),
                            **(environment or {}), "TE_COMMAND_ID": COMMAND_ID}

    @classmethod
    def trusted(cls, project, store, work, environment=None):
        return cls(project, None, None, store, work, environment)

    def launch(self, argv, **options):
        with interruptible(), subprocess.Popen(argv, **options) as process:
            try:
                output, _ = process.communicate()
            except BaseException:
                with contextlib.suppress(ProcessLookupError):
                    process.terminate()
                try:
                    process.communicate(timeout=STOP_GRACE)
                except subprocess.TimeoutExpired:
                    with contextlib.suppress(ProcessLookupError):
                        process.kill()
                    process.wait()
                raise
        return process.returncode, output

    def run(self, command, *arguments, config=None, input_root=None, commit=None):
        if os.name == "nt" and self.pass_fds:
            raise ValueError("Gihon cannot inherit POSIX lock descriptors on native Windows")
        returncode, stdout = self.launch(
            [self.program, "--config", config or self.config, "--store", self.store,
             *options(input_root=input_root or self.input_root, commit=commit or self.commit),
             command, *arguments],
            env=self.environment, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            **({"pass_fds": self.pass_fds} if os.name != "nt" else {}))
        if returncode:
            raise ValueError(f"gihon {command} stopped with status {returncode}")
        return json.loads(stdout)

    def require_support(self):
        """Check the CLI contract, not the readiness of the caller's graph or environment.

        An instance checks its own executable once. Normal `run` validates the real graph and its tools
        before dispatch; a separate `plan` or `--preflight` would repeat those probes.
        """
        if self.supported:
            return
        with tempfile.TemporaryDirectory(prefix="support-", dir=self.work) as temporary:
            config = Path(temporary, "Gihon.toml")
            isolated = sys.platform != "win32"
            products = {"probe": {
                "generated": [config.name], "tools": {"gihon": [str(self.program), "--version"]},
                "isolated": isolated, "empty_files": ["empty"] if isolated else [], "commit_bound": True,
                "target": "any", "command": ["false"]}}
            if not isolated:
                # Windows parses these declarations but cannot execute them. DX12 does not require isolation.
                products["isolated_declaration"] = {
                    "generated": [config.name], "isolated": True, "empty_files": ["empty"],
                    "target": "any", "command": ["false"]}
            write_declarations(config, "support", products)
            try:
                probe = self.run("plan", "--explain", "--product", "probe",
                                 config=config, input_root=temporary, commit="1" * 40)
                supported = probe["products"]["probe"]["fingerprint"]["toolchain"] != TOOLCHAIN
            except (ValueError, KeyError):
                supported = False
        if not supported:
            raise ValueError("This Gihon program lacks required tool, commit-bound, or isolation declaration support. "
                             f"Use Gihon {GIHON_CRATE_VERSION}.")
        self.supported = True

    def declare(self, products):
        """Write the product graph. PRODUCTS maps each name to its Gihon fields, without the toolchain label."""
        self.require_support()
        write_declarations(self.config, self.project, products)

    def plan(self, base=None, prior_inventory=None, products=()):
        """Explain each selected product without running a producer."""
        plan = self.run("plan", "--explain", *bases(base), *options(prior_inventory=prior_inventory),
                        *repeated("product", products))
        return {name: {**{key: decision[key] for key in ("action", "affected", "reasons")}, **plan["explanations"][name]}
                for name, decision in plan["products"].items()}

    def build(self, base=None, resume=None, jobs=None, checkpoint_log=None, products=(),
              fail_fast=False, keep_going=False):
        """Return Gihon's own record. BASE can name one pin or several trusted manifest/checkpoint pins."""
        return self.run("build", "--diagnostics", *bases(base),
                        *options(resume=resume, jobs=jobs, checkpoint_log=checkpoint_log),
                        *(["--fail-fast"] if fail_fast else []), *(["--keep-going"] if keep_going else []),
                        *repeated("product", products))

    def schedule(self, output, products=(), base=()):
        """Pin a graph without probes; report reusable products from independently trusted base pins."""
        return self.run("schedule", "--output", output, *bases(base), *repeated("product", products))

    def execute(self, plan, pin, capabilities=(), products=(), base=None, resume=None, jobs=None,
                checkpoint_log=None, fail_fast=False, keep_going=False):
        """Validate the pinned graph and local tools, then execute it through Gihon's scheduler once."""
        return self.run("run", *bases(base),
                        *options(plan=plan, pin=pin, resume=resume, jobs=jobs, checkpoint_log=checkpoint_log),
                        *(["--fail-fast"] if fail_fast else []), *(["--keep-going"] if keep_going else []),
                        *repeated("capability", capabilities), *repeated("product", products))

    def fan_in(self, plan, pin, manifests, products=()):
        """Check exact coverage and merge independently pinned result manifests."""
        return self.run("fan-in", *options(plan=plan, pin=pin), *repeated("manifest", manifests),
                        *repeated("product", products))

    def inventory(self, output, products=()):
        """Save the selected input records so a later plan can name changed files."""
        record = self.run("inventory", *repeated("product", products))
        with output.open("x") as file:
            json.dump(record, file)

    # These commands read only the store. They need no declarations and no tools.
    def recover(self, pin, products, output):
        """Create the directory OUTPUT with one entry for each product, under its name."""
        # Gihon writes several products below its output, but one product directly to it.
        if len(products) == 1:
            output.mkdir()
            output /= products[0]
        return self.run("recover", *self.selection(pin, products), "--output", output)

    def export(self, pin, products, output, checkpoint=False):
        return self.run("export", *self.selection(pin, products, checkpoint), "--output", output)

    def receive(self, pin, products, source, checkpoint=False):
        return self.run("receive", *self.selection(pin, products, checkpoint), "--input", source)

    def selection(self, pin, products, checkpoint=False):
        return ["--project", self.project, "--checkpoint" if checkpoint else "--manifest", pin,
                *repeated("product", products)]


def options(**values):
    return [part for name, value in values.items() if value is not None
            for part in ("--" + name.replace("_", "-"), str(value))]


def repeated(name, values):
    return [part for value in values for part in ("--" + name, str(value))]


def bases(value):
    """Keep strict resume separate from Gihon's per-product reuse across trusted base pins."""
    return repeated("base", () if value is None else (value,) if isinstance(value, str) else value)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    add_arguments(parser)
    parser.add_argument("--prepare-crate", action="store_true",
                        help="prepare the checksum-pinned public crate, with offline reuse of a valid program")
    parser.add_argument("--prepare-key", action="store_true",
                        help="print the bootstrap cache identity without preparing or running a program")
    parser.add_argument("--request", help="check a transferred plan request against the public bootstrap identity")
    args = parser.parse_args(argv)
    try:
        if args.prepare_key:
            if args.prepare_crate or args.request or args.gihon or args.gihon_sha256:
                raise ValueError("--prepare-key cannot prepare or select a program")
            print(PREPARED_KEY)
            return
        if args.request is not None:
            verify_request(json.loads(args.request))
        program, digest, record = args.gihon, args.gihon_sha256, None
        if args.prepare_crate:
            if program is not None or digest is not None:
                raise ValueError("Preparation cannot select another Gihon program")
            record = prepare_crate()
            program, digest = record["program"], record["sha256"]
        with tempfile.TemporaryDirectory(prefix="terminal-engine-gihon-") as temporary:
            work = Path(temporary).resolve()
            Gihon("support", program, digest, work / "store", work).require_support()
        if record:
            print(json.dumps(record, indent=2))
    except (OSError, ValueError, tarfile.TarError, subprocess.SubprocessError) as error:
        parser.exit(1, f"Gihon check failed: {error}\n")


if __name__ == "__main__":
    main()
