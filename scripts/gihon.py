#!/usr/bin/env python3
"""Check that a private Gihon program is trusted and supported. Nothing is built or downloaded.

The optional packaging commands import this module to run the program that you supply.
"""

import argparse
import contextlib
import fcntl
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

# The private Gihon revision whose command line and store format this repository supports.
GIHON_REVISION = "8839e704ca2ed524db41cb5c3728f38765a8a456"
# Gihon replaces this label with one digest of the declared tools.
TOOLCHAIN = "declared tools"


def add_arguments(parser):
    parser.add_argument("--gihon", type=Path, required=True,
                        help=f"trusted program built from private Gihon revision {GIHON_REVISION}")
    parser.add_argument("--gihon-sha256", required=True, help="its SHA-256 from your own record")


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


class Gihon:
    """One trusted Gihon program with the caller's store and a private working directory."""

    def __init__(self, project, program, digest, store, work, environment=None):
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

    def run(self, command, *arguments, config=None, input_root=None):
        result = subprocess.run([self.program, "--config", config or self.config, "--store", self.store,
                                 *options(input_root=input_root or self.input_root), command, *arguments],
                                env=self.environment, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                pass_fds=self.pass_fds)
        if result.returncode:
            raise ValueError(f"gihon {command} stopped with status {result.returncode}")
        return json.loads(result.stdout)

    def require_support(self):
        """Refuse a program that cannot isolate producers or include declared tools in the package identity."""
        with tempfile.TemporaryDirectory(prefix="support-", dir=self.work) as temporary:
            config = Path(temporary, "Gihon.toml")
            write_declarations(config, "support", {"probe": {
                "generated": [config.name], "tools": {"gihon": [str(self.program), "--version"]},
                "isolated": True, "target": "any", "command": ["false"]}})
            try:
                probe = self.run("plan", "--explain", config=config, input_root=temporary)
                supported = probe["products"]["probe"]["fingerprint"]["toolchain"] != TOOLCHAIN
            except (ValueError, KeyError):
                supported = False
        if not supported:
            raise ValueError("This Gihon program cannot isolate producers, track tools or explain plans. "
                             f"To plan or build, use revision {GIHON_REVISION}")

    def declare(self, products):
        """Write the product graph. PRODUCTS maps each name to its Gihon fields, without the toolchain label."""
        self.require_support()
        write_declarations(self.config, self.project, products)

    def plan(self, base=None, prior_inventory=None):
        """Explain each product without running a producer."""
        plan = self.run("plan", "--explain", *options(base=base, prior_inventory=prior_inventory))
        return {name: {**{key: decision[key] for key in ("action", "affected", "reasons")}, **plan["explanations"][name]}
                for name, decision in plan["products"].items()}

    def build(self, base=None, resume=None, jobs=None, checkpoint_log=None):
        """Return Gihon's own record: digest, manifest, built and diagnostics."""
        return self.run("build", "--diagnostics",
                        *options(base=base, resume=resume, jobs=jobs, checkpoint_log=checkpoint_log))

    def inventory(self, output):
        """Save the input file records of the declared products. A later plan can name the files that changed."""
        record = self.run("inventory")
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

    def export(self, pin, products, output):
        return self.run("export", *self.selection(pin, products), "--output", output)

    def receive(self, pin, products, source):
        return self.run("receive", *self.selection(pin, products), "--input", source)

    def selection(self, pin, products):
        return ["--project", self.project, "--manifest", pin,
                *(part for name in products for part in ("--product", name))]


def options(**values):
    return [part for name, value in values.items() if value is not None
            for part in ("--" + name.replace("_", "-"), str(value))]


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    add_arguments(parser)
    args = parser.parse_args()
    try:
        with tempfile.TemporaryDirectory(prefix="terminal-engine-gihon-") as temporary:
            work = Path(temporary).resolve()
            Gihon("support", args.gihon, args.gihon_sha256, work / "store", work).require_support()
    except (OSError, ValueError) as error:
        parser.exit(1, f"Gihon check failed: {error}\n")


if __name__ == "__main__":
    main()
