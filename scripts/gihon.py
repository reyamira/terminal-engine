#!/usr/bin/env python3
"""Run the pinned private Gihon CLI. Pins select bytes, not release approval.

Prepare a local CLI with --prepare-source PATH. No program is downloaded or found on PATH.
"""

import argparse
import contextlib
import fcntl
import hashlib
import json
import os
from pathlib import Path
import subprocess
import re
import shutil
import signal
import sys
import tempfile

# The private Gihon revision whose command line and store format this repository supports.
GIHON_REVISION = "7c59f81744b2f407bcf35a8f9214893a807ab4a3"
# Set only after the public crate has been independently published and approved.
GIHON_CRATE_VERSION = None
ROOT = Path(__file__).resolve().parents[1]
PREPARED = ROOT / "target/tools/gihon" / GIHON_REVISION
# Gihon replaces this label with one digest of the declared tools.
TOOLCHAIN = "declared tools"
# Gihon allows 15 seconds for producers; leave time for its own durable cleanup.
STOP_GRACE = 30


def add_arguments(parser):
    parser.add_argument("--gihon", type=Path,
                        help=f"trusted program from Gihon {GIHON_REVISION} (default: TE_GIHON or prepared CLI)")
    parser.add_argument("--gihon-sha256",
                        help="independently trusted SHA-256 (default: TE_GIHON_SHA256 or prepared CLI record)")


def program_selection(program=None, digest=None):
    """Resolve an explicit pair, an environment pair, or the locally prepared revision."""
    if program is None and digest is None:
        program, digest = os.environ.get("TE_GIHON"), os.environ.get("TE_GIHON_SHA256")
    if program is None and digest is None:
        try:
            record = json.loads((PREPARED / "trust.json").read_text())
        except FileNotFoundError:
            raise ValueError("Prepare Gihon with scripts/gihon.py --prepare-source PATH, "
                             "or supply --gihon and --gihon-sha256") from None
        if not isinstance(record, dict) or record.get("schema") != 1 or record.get("revision") != GIHON_REVISION:
            raise ValueError("The prepared Gihon record does not match the pinned revision")
        if record.get("crate_version") is not None and record["crate_version"] != GIHON_CRATE_VERSION:
            raise ValueError("The prepared Gihon crate does not match the pinned public version")
        program, digest = PREPARED / "gihon", record.get("sha256")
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


def prepare(source):
    """Build the exact clean local revision as a static Linux CLI, then save its private trust record."""
    source = source.resolve(strict=True)
    def require_source():
        revision = subprocess.check_output(["git", "-C", source, "rev-parse", "HEAD"], text=True).strip()
        dirty = subprocess.check_output(["git", "-C", source, "status", "--porcelain", "--untracked-files=all"])
        if revision != GIHON_REVISION or dirty:
            raise ValueError(f"Gihon source must be clean at exact revision {GIHON_REVISION}")

    require_source()
    PREPARED.parent.mkdir(parents=True, exist_ok=True)
    with locked(PREPARED.parent / ".prepare.lock"):
        PREPARED.mkdir(exist_ok=True)
        target = "x86_64-unknown-linux-gnu"
        environment = {**os.environ, "RUSTFLAGS": "-C target-feature=+crt-static",
                       "RUSTC_WRAPPER": "", "RUSTC_WORKSPACE_WRAPPER": ""}
        subprocess.run(["cargo", "build", "--locked", "--offline", "--bin", "gihon",
                        "--target", target, "--target-dir", PREPARED / "build"],
                       cwd=source, env=environment, check=True)
        require_source()
        return publish_prepared(PREPARED / "build" / target / "debug/gihon", target=target, static=True)


def prepare_crate():
    """Prepare only the centrally approved public crate; never use private Git in hosted CI."""
    if GIHON_CRATE_VERSION is None:
        raise ValueError("no published Gihon crate is pinned")
    PREPARED.parent.mkdir(parents=True, exist_ok=True)
    with locked(PREPARED.parent / ".prepare.lock"):
        PREPARED.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="crate-", dir=PREPARED) as temporary:
            install = Path(temporary, "install")
            subprocess.run(["cargo", "install", "gihon", "--version", f"={GIHON_CRATE_VERSION}",
                            "--locked", "--root", install], check=True)
            return publish_prepared(install / "bin/gihon", crate_version=GIHON_CRATE_VERSION)


def publish_prepared(source, **identity):
    """Check the built CLI before replacing the local program and its trust record."""
    with tempfile.TemporaryDirectory(prefix="prepare-", dir=PREPARED) as temporary:
        work = Path(temporary)
        program = work / "gihon"
        shutil.copyfile(source, program)
        program.chmod(0o700)
        with program.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        support = work / "support"
        support.mkdir()
        Gihon("support", program, digest, support / "store", support).require_support()
        record = {"schema": 1, "revision": GIHON_REVISION, "sha256": digest, **identity}
        trust = work / "trust.json"
        trust.write_text(json.dumps(record, indent=2) + "\n")
        os.replace(program, PREPARED / "gihon")
        os.replace(trust, PREPARED / "trust.json")
    return {"program": str(PREPARED / "gihon"), **record}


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
    with path.open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        yield lock.fileno()


@contextlib.contextmanager
def interruptible():
    """Unwind default termination signals so Gihon can stop its producer groups before Python exits."""
    handled = [number for number in (signal.SIGTERM, signal.SIGHUP)
               if signal.getsignal(number) == signal.SIG_DFL]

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
        self.program = work / "gihon"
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
        # Tool probes and producers get only this environment. Name a setting that can change a product
        # in the product's `environment` field.
        self.environment = {"PATH": os.environ["PATH"], "HOME": str(work), "TMPDIR": str(work), **(environment or {})}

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
        returncode, stdout = self.launch(
            [self.program, "--config", config or self.config, "--store", self.store,
             *options(input_root=input_root or self.input_root, commit=commit or self.commit),
             command, *arguments],
            env=self.environment, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            pass_fds=self.pass_fds)
        if returncode:
            raise ValueError(f"gihon {command} stopped with status {returncode}")
        return json.loads(stdout)

    def require_support(self):
        """Require isolated trees, tool identities, empty files, and commit-bound declarations."""
        with tempfile.TemporaryDirectory(prefix="support-", dir=self.work) as temporary:
            config = Path(temporary, "Gihon.toml")
            write_declarations(config, "support", {"probe": {
                "generated": [config.name], "tools": {"gihon": [str(self.program), "--version"]},
                "isolated": True, "empty_files": ["empty"], "commit_bound": True,
                "target": "any", "command": ["false"]}})
            try:
                probe = self.run("plan", "--explain", config=config, input_root=temporary, commit="1" * 40)
                supported = probe["products"]["probe"]["fingerprint"]["toolchain"] != TOOLCHAIN
            except (ValueError, KeyError):
                supported = False
        if not supported:
            raise ValueError("This Gihon program lacks required isolation, tool, or commit-bound support. "
                             f"Use revision {GIHON_REVISION}")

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
        """Execute a pinned graph through Gihon's capability-aware scheduler."""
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


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    add_arguments(parser)
    preparation = parser.add_mutually_exclusive_group()
    preparation.add_argument("--prepare-source", type=Path,
                             help="build the pinned revision from a clean local checkout into ignored target/")
    preparation.add_argument("--prepare-crate", action="store_true",
                             help="build the approved pinned public crate into ignored target/")
    args = parser.parse_args()
    try:
        if args.prepare_source or args.prepare_crate:
            if args.gihon is not None or args.gihon_sha256 is not None:
                raise ValueError("Preparation cannot select another Gihon program")
            result = prepare(args.prepare_source) if args.prepare_source else prepare_crate()
            print(json.dumps(result, indent=2))
        else:
            with tempfile.TemporaryDirectory(prefix="terminal-engine-gihon-") as temporary:
                work = Path(temporary).resolve()
                Gihon("support", args.gihon, args.gihon_sha256, work / "store", work).require_support()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Gihon check failed: {error}\n")


if __name__ == "__main__":
    main()
