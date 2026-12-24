"""Run the hosted Linux checks as one Gihon product graph.

ci.py decides which checks an event requires. This module decides which of them already have a receipt for
exactly these inputs, runs the others on their runners and combines the receipts.
products.py assigns the inputs to the checks. Local releases run some of the same checks, and
release_checks.py declares those once for both graphs.

A receipt proves only that a check passed with its declared inputs. It never approves, signs or publishes.

Trust between jobs and runs:
- Jobs of one run pass pins as job outputs. Artifacts carry the bytes, and Gihon checks them against the pins.
- Runs pass a record in an Actions cache. GitHub limits a cache to the branch or pull request that wrote it.
  The cache key holds the pin, so the stored bytes cannot choose it. `main` never reads a record of a pull request.

The plan job cannot probe the tools of another job, so it accepts a receipt only if the tools are known to match.
The workflows pin Rust and Zig, and the inputs contain the workflows. All other tools come from the runner image,
so the cache key also holds the image version. FLOATING checks get tools that neither one fixes.
"""

import contextlib
from dataclasses import dataclass, replace
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import tempfile

from gihon import Gihon, trusted_program
from products import BROWSER_SCOPES, CHECKS, CONTRACTS, REUSABLE, TARGET, owner
from release_checks import linux_check

ROOT = Path(__file__).resolve().parents[1]
PROJECT = "terminal-engine-ci"
WORK = ROOT / "target/gihon-ci"
PLAN = WORK / "plan"  # The artifact of the plan job: the program, the plan and the reused products.
RESULTS = WORK / "results"  # Downloaded results, each below its artifact name.
RECORDS = WORK / "records"  # Restored and saved caches, one directory for each scope.
RESULT = WORK / "result"  # The result of this job.
BUNDLE = "gihon.bundle"
VT = "vt"
RUNNER = "linux-x64"
BUILDER = "zig"  # Only the job that builds VT has this capability. Other jobs need its pinned result.
VT_KEY = ROOT / "crates/native/libghostty-vt-sys/native/ci_vt.py"
VT_FILES = ("LICENSE-APACHE", "LICENSE-MIT", "crates/bindings/licenses/", "scripts/ci-vt.py", "scripts/ci-vt-package.sh",
            *(f"crates/native/libghostty-vt-sys/{name}" for name in ("LICENSE", "LICENSE-APACHE", "UPSTREAM", "licenses/")))
# The names of the shared declarations in release_checks.py.
SHARED = {**dict.fromkeys(CONTRACTS, "contracts"), "source": "source", "gpu": "vulkan"}
COMMANDS = {
    # The hosted graph selects each contract group separately.
    **{name: ("bash", "scripts/check-behavior.sh", name) for name in CONTRACTS},
    **{name: ("bash", "scripts/check-browser.sh", name) for name in BROWSER_SCOPES},
    "clients": ("bash", "scripts/check-native-sdks.sh"),
}
# Workflows and CI scripts choose compilers and settings, so every receipt also depends on them.
DEFINITION = (".github/", "scripts/ci", "scripts/products.py", "scripts/gihon.py")
# The setup steps of these jobs can download the newest Node, .NET, Java or Swift of a version range.
# They always run when selected. The SDK gate probes its real tools and reuses its own products.
FLOATING = frozenset({"clients", "wasm"})
# These settings change what a check compiles, so they belong to its receipt.
SETTINGS = {
    "gpu": ("CARGO_PROFILE_RELEASE_OPT_LEVEL",),
    "clients": ("CARGO_PROFILE_RELEASE_OPT_LEVEL", "TE_CI_LLD", "TE_CI_KOTLIN_SINGLE", "TE_CI_SWIFT_ONONE"),
}
# The routine SDK gate. A full or release gate has its own policy and baselines, so its receipt differs.
ROUTINE_CLIENTS = {"policy": "routine", "baseline": "none"}
# A producer never needs a token or the Actions runtime credentials.
PRIVATE = ("GH_TOKEN", "GITHUB_TOKEN", "ACTIONS_RUNTIME_TOKEN", "ACTIONS_ID_TOKEN_REQUEST_TOKEN")


def tracked_files():
    return os.fsdecode(subprocess.check_output(["git", "ls-files", "-z"], cwd=ROOT)).split("\0")[:-1]


def vt_identity():
    """The packaged crate owns this key. It leaves out the crate version, so a version change keeps the VT build."""
    return runpy.run_path(str(VT_KEY))["key"]()


def declarations(clients, files):
    """Return every product. CLIENTS holds the policy and the baselines of the SDK gate."""
    rust = {"rustc": ["rustc", "-Vv"], "cc": ["cc", "--version"]}
    products = {VT: {
        # The key covers the native sources. The files are the notices and the packaging of the public archive.
        "generated": [path for path in files if path.startswith(VT_FILES)],
        "settings": {"runner": "ubuntu-24.04", "vt": vt_identity()},
        "requires": [RUNNER, BUILDER], "target": TARGET, "tools": {**rust, "zig": ["zig", "version"]},
        "command": ["bash", "scripts/ci-vt-package.sh"]}}
    areas = {path: owner(path) for path in files}
    shared = {name: linux_check(name) for name in set(SHARED.values())}
    for name in sorted(REUSABLE):
        inputs = [path for path, area in areas.items() if name in area.checks | area.outdates]
        command = COMMANDS.get(name)
        if name in SHARED:
            declared, common = shared[SHARED[name]]
            declared = set(declared)
            inputs = [path for path in inputs if path in declared or path.startswith(DEFINITION)]
            command = command or common
        products[name] = {
            "generated": inputs,
            "settings": {"runner": "ubuntu-24.04"}, "environment": SETTINGS.get(name, ()),
            "requires": [RUNNER], "target": "wasm32-unknown-unknown" if name == "wasm" else TARGET, "tools": rust,
            "dependencies": [VT] if CHECKS[name].uses_vt else [],
            "verify": clients if name == "clients" else {"policy": "routine", "baseline": "none"},
            "command": ["bash", "scripts/ci-check.sh", *command]}
    return products


@contextlib.contextmanager
def session():
    WORK.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="te-ci-") as temporary:
        environment = {name: value for name, value in os.environ.items() if name not in PRIVATE}
        # The checks create sockets below TMPDIR. A longer path could exceed the socket path limit.
        environment.setdefault("TMPDIR", tempfile.gettempdir())
        gihon = Gihon(PROJECT, None, None, WORK / "store", Path(temporary).resolve(), environment)
        gihon.input_root = ROOT
        yield gihon


def bundle(gihon, pin, products, directory):
    """Write one closure and its product names. Return its own pin."""
    directory.mkdir(parents=True, exist_ok=True)
    return gihon.export(pin, products, directory / BUNDLE)["digest"]


@dataclass(frozen=True)
class Record:
    """The reusable products of an earlier run."""

    scope: str
    pin: str
    artifacts: dict
    reusable: frozenset


def read_records(gihon, keys, plan):
    """Return the usable records, `main` first. A missing or damaged record costs only reuse."""
    records = []
    for scope in ("main", "pr"):
        pin = keys.get(scope, "").rpartition("-")[2]
        if not pin:
            continue
        directory = RECORDS / scope
        try:
            products = json.loads((directory / "products.json").read_text())
            artifacts = gihon.receive(pin, products, directory / BUNDLE)["manifest"]["artifacts"]
        except (OSError, ValueError, KeyError) as error:
            print(f"Cannot use the {scope} record ({error}); running its checks.")
            continue
        reusable = gihon.schedule(plan.with_name(f"{scope}.json"), base=(pin,))["reusable"]
        records.append(Record(scope, pin, artifacts, frozenset(reusable)))
    return records


def schedule(selection, keys):
    """Pin the graph and prepare the artifact of the plan job. Return the request for the other jobs.

    The plan always covers the whole graph, so receipts of unselected checks stay available to later runs.
    """
    wanted = set(selection["wanted"])
    PLAN.mkdir(parents=True)
    program, digest = trusted_program()
    shutil.copyfile(program, PLAN / "gihon")
    with session() as gihon:
        gihon.declare(declarations(selection["clients"], tracked_files()))
        pin = gihon.schedule(PLAN / "plan.json")["digest"]
        records = read_records(gihon, keys, gihon.work / "plan.json")
        if selection["fresh"]:
            # An explicit run repeats every check. It can still use the VT build that `main` proved.
            records = [replace(record, reusable=record.reusable & {VT}) for record in records if record.scope == "main"]
        # On equal value the first record wins, so `main` precedes the pull request.
        best = max(records, key=lambda record: len(record.reusable), default=None)
        reusable = set(best.reusable) if best else set()
        reusable -= set(selection["rebuild"])
        base = None
        if reusable:
            base = {"pin": bundle(gihon, best.pin, sorted(reusable), PLAN), "products": sorted(reusable)}
    run = wanted - reusable
    if any(CHECKS[name].uses_vt for name in run - {VT}) and VT not in reusable:
        run.add(VT)
    trusted_vt = {record.artifacts[VT]["id"] for record in records if record.scope == "main" and VT in record.artifacts}
    return {"program": digest, "plan": pin, "clients": selection["clients"], "scope": selection["scope"],
            "image": selection["image"],
            "wanted": sorted(wanted), "run": sorted(run), "base": base,
            # A merge repeats checks that used a VT build which only the pull request wrote.
            "vt_pr_only": VT in reusable and best.artifacts[VT]["id"] not in trusted_vt}


def receive_result(gihon, result):
    return gihon.receive(result["pin"], result["products"], RESULTS / result["artifact"] / BUNDLE)


def run(products, slot, request=None, vt=None):
    """Run these products here and export their closure. Return the result for the other jobs.

    With a request, run them as pinned by the plan job. VT comes from its own job or from the plan artifact.
    A direct manual run has no request. It schedules its products itself and builds VT in this job.
    """
    with session() as gihon:
        gihon.declare(declarations(request["clients"] if request else ROUTINE_CLIENTS, tracked_files()))
        capabilities, base = {RUNNER}, ()
        if request:
            plan, pin = PLAN / "plan.json", request["plan"]
            if vt:
                base = (receive_result(gihon, vt)["digest"],)
            elif request["base"]:
                base = (gihon.receive(request["base"]["pin"], request["base"]["products"], PLAN / BUNDLE)["digest"],)
        else:
            plan = gihon.work / "plan.json"
            pin = gihon.schedule(plan, products)["digest"]
        if not request or VT in products:
            capabilities.add(BUILDER)
        build = gihon.execute(plan, pin, sorted(capabilities), products, base=base)
        exported = bundle(gihon, build["digest"], products, RESULT)
    attempt = f"{os.environ['GITHUB_RUN_ID']}-{os.environ['GITHUB_RUN_ATTEMPT']}"
    result = {"artifact": f"gihon-{attempt}-{slot}", "pin": exported, "products": sorted(products),
              "image": os.environ.get("ImageVersion", "")}
    return result, build["diagnostics"]["products"]


def recover_vt(result, output):
    """Write the public archive of the VT build that this job made to the new directory OUTPUT."""
    with session() as gihon:
        gihon.recover(result["pin"], [VT], output)


def recordable(request, results, available):
    """Return the products whose tools a later plan job on this runner image can know."""
    foreign = {name for result in results if result["image"] != request["image"] for name in result["products"]}
    kept = set(available) - foreign - FLOATING
    return sorted(name for name in kept if name == VT or VT in kept or not CHECKS[name].uses_vt)


def fan_in(request, results):
    """Combine the reused and new receipts. Return the record pin and the selected checks without a receipt."""
    with session() as gihon:
        gihon.declare(declarations(request["clients"], tracked_files()))
        received = []
        if request["base"]:
            received.append(gihon.receive(request["base"]["pin"], request["base"]["products"], PLAN / BUNDLE))
        # A failed job can name a result that it did not upload. Its checks then count as missing.
        received += [receive_result(gihon, result) for result in results
                     if (RESULTS / result["artifact"] / BUNDLE).is_file()]
        available = sorted({name for transfer in received for name in transfer["manifest"]["artifacts"]})
        if not available:
            return None, request["wanted"]
        merged = gihon.fan_in(PLAN / "plan.json", request["plan"], [transfer["digest"] for transfer in received],
                              available)
        pin, kept = None, recordable(request, results, available)
        if request["scope"] and request["image"] and kept:
            directory = RECORDS / request["scope"]
            shutil.rmtree(directory, ignore_errors=True)
            pin = bundle(gihon, merged["digest"], kept, directory)
            (directory / "products.json").write_text(json.dumps(kept) + "\n")
    return pin, sorted(set(request["wanted"]) - merged["manifest"]["artifacts"].keys())
