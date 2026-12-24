"""Declare and run every build and check of this repository's CI as one Gihon product graph.

ci.py decides which products an event requires. This module merges the declarations, decides which selected
products already have a receipt for exactly these inputs, runs the others on their hosts and combines the receipts.
Other modules contribute declarations, never a second plan. products.py assigns the inputs to the Linux checks.
Local releases run some of the same checks in their own private graph. release_checks.py declares those once for both.

A receipt proves only that a check passed with its declared inputs. It never approves, signs or publishes.

Every host validates the pinned plan against its own checkout, so all declarations are identical on all hosts.
Host facts belong only to `tools` and `environment`, which Gihon reads where it runs the producer.

Trust between jobs and runs:
- Jobs of one run pass pins as job outputs. Artifacts carry the bytes, and Gihon checks them against the pins.
- Runs pass a record in an Actions cache. GitHub limits a cache to the branch or pull request that wrote it.
  The cache key holds the pin, so the stored bytes cannot choose it. `main` never reads a record of a pull request.
- A failed job passes its finished products to a rerun of itself in the same way. Only the same plan can use them.

The plan job cannot probe the tools of another job, so it accepts a receipt only if the tools are known to match.
The inputs contain the workflows, which pin Rust, and the pins of Zig. All other tools come from the runner image,
so the cache key also holds the image version. FLOATING checks get tools that neither one fixes.
Platform checks and archives run only on explicit requests, which always repeat them, so no record holds them.
"""

import contextlib
from dataclasses import dataclass
from functools import partial
import json
import os
from pathlib import Path
import platform
import runpy
import shutil
import subprocess
import tempfile
import uuid

import browser_gihon
from build_identity import probe
import ci_preflight
from gihon import BOOTSTRAP_IDENTITY, Gihon, locked, repeated, verify_request
from gihon_history import available_pins, build_recorded, checkpoints
import gpu_products
import native_platforms
from products import BROWSER_SCOPES, CHECKS, CONTRACTS, REUSABLE, TARGET, Context, definition, owner
from release_checks import LINUX_RUST, linux_check, workspace_files
import source_inventory
import tool_products

ROOT = Path(__file__).resolve().parents[1]
PROJECT = "terminal-engine-ci"
WORK = ROOT / "target/gihon-ci"
STORE = WORK / "store"
PLAN = WORK / "plan"  # The artifact of the plan job: the plan and the reused products.
RESULTS = WORK / "results"  # Downloaded results, each below its artifact name.
RECORDS = WORK / "records"  # Restored and saved caches, one directory for each scope.
RESULT = WORK / "result"  # The result of this job.
PROGRESS = WORK / "progress"  # The finished products of this job after a failure.
BUNDLE = "gihon.bundle"
CONTRIBUTORS = (ci_preflight, native_platforms, gpu_products, browser_gihon, tool_products)
VT = "vt"
VT_EXAMPLE = "vt_example"  # An independent program, linked with the exact archive of the VT build.
RUNNER = "linux-x64"
HOSTS = {("Linux", "x86_64"): RUNNER, ("Linux", "aarch64"): "linux-arm64", ("Darwin", "arm64"): "macos-arm64",
         ("Darwin", "x86_64"): "macos-x64", ("Windows", "AMD64"): "windows-x64"}
# Every host has this capability. Gihon gives a product without a requirement another identity in `plan` than in `run`.
ANY_HOST = "any"
BUILDER = "zig"  # Only a job that builds the shared VT has this capability. Other jobs need its pinned result.
VT_KEY = ROOT / "crates/native/libghostty-vt-sys/native/ci_vt.py"
VT_FILES = ("LICENSE-APACHE", "LICENSE-MIT", "crates/bindings/licenses/", "scripts/ci-vt.py", "scripts/ci-vt-package.sh",
            *(f"crates/native/libghostty-vt-sys/{name}" for name in ("LICENSE", "LICENSE-APACHE", "UPSTREAM", "licenses/")))
# The names of the shared declarations in release_checks.py.
SHARED = {**dict.fromkeys(CONTRACTS, "contracts"), "source": "source", "gpu": "vulkan"}
COMMANDS = {
    # The hosted graph selects each contract group separately.
    **{name: ("bash", "scripts/behavior-producer.sh", name) for name in CONTRACTS},
    # Without --producer, this script is a public entry point that uses this graph.
    **{name: ("bash", "scripts/check-browser.sh", "--producer", name) for name in BROWSER_SCOPES},
    "clients": ("bash", "scripts/check-native-sdks.sh"),
}
# The setup steps of these jobs can download the newest Node, .NET, Java or Swift of a version range.
# They always run when selected. The SDK gate probes its real tools and reuses its own products.
FLOATING = frozenset({"clients", "wasm"})
RECORDED = (REUSABLE - FLOATING) | {VT, VT_EXAMPLE} | {ci_preflight.PREFIX + name for name in ci_preflight.COMMANDS}
# The programs and settings of each check. A record of an earlier run needs the same runner image instead,
# but a local receipt and a partial rerun have only these identities.
_COMPILER = ("settings", "cargo", "cc", "cxx", "ar", "ld")
_TERMINAL = ("tic", "terminal")
_VT_BUILD = ("zig", "native-sources")
_HOST_TOOLS = {"bash": ("bash", "--version"), "libc": ("ldd", "--version"),
               "python": ("python3", "-I", "-c", "import sys; print(sys.version)")}
TOOLS = {
    VT: {"build": probe(*_COMPILER, "rust", *_VT_BUILD)},
    VT_EXAMPLE: {"build": probe(*_COMPILER, "rust")},
    # behavior-producer.sh selects this toolchain itself.
    **{name: {"build": probe(*_COMPILER, f"rust={LINUX_RUST}", *_TERMINAL)} for name in CONTRACTS},
    "source": {"build": probe(*_COMPILER, "rust"), "git": ("git", "--version"), "tar": ("tar", "--version"),
               "gzip": ("gzip", "--version")},
    "gpu": {"build": probe(*_COMPILER, "rust")},
    "wasm": {"build": probe(*_COMPILER, "rust", "std=wasm32-unknown-unknown", *_VT_BUILD),
             "node": ("node", "-p", "JSON.stringify(process.versions)"), "npm": ("npm", "--version"),
             "wasm_bindgen": ("target/wasm-bindgen-0.2.130/bin/wasm-bindgen", "--version")},
    "host": {"build": probe(*_COMPILER, "rust", *_TERMINAL)},
    "clients": {},
}
# The SDK gate is itself a graph. It probes the tools of every language and writes files that no receipt holds.
# Only a rerun of the same Actions run can use its receipt. Every other run starts the gate, which reuses its products.
RUN = "TE_RUN_ID"
# A producer never needs a token or the Actions runtime credentials.
PRIVATE = ("GH_TOKEN", "GITHUB_TOKEN", "ACTIONS_RUNTIME_TOKEN", "ACTIONS_ID_TOKEN_REQUEST_TOKEN",
           "ACTIONS_ID_TOKEN_REQUEST_URL", "GITHUB_OUTPUT", "GITHUB_ENV", "GITHUB_PATH", "GITHUB_STEP_SUMMARY")


def git(*arguments):
    return os.fsdecode(subprocess.check_output(["git", *arguments], cwd=ROOT))


def tracked_files():
    return git("ls-files", "-z").split("\0")[:-1]


def is_checkout():
    """Whether Git tracks this tree. An extracted source archive has a list of its files instead.

    Such an archive can lie inside another repository, where Git commands would describe that repository.
    """
    return (ROOT / ".git").exists()


def source_commit():
    return git("rev-parse", "HEAD").strip() if is_checkout() else None


def local_files():
    """Return the tracked files of this worktree and new files that Git does not ignore, or those of the archive.

    A build can read a new file before it is in the index, so its content must be part of the local receipt.
    """
    if not is_checkout():
        return [*source_inventory.inventory(), source_inventory.MANIFEST]
    names = git("ls-files", "-z", "--cached", "--others", "--exclude-standard").split("\0")[:-1]
    return sorted({name for name in names if (ROOT / name).is_file()})


def host():
    """Return the capability label of this machine."""
    machine = platform.system(), platform.machine()
    if machine not in HOSTS:
        raise ValueError(f"No product declares this host: {' '.join(machine)}")
    return HOSTS[machine]


def vt_identity():
    """The packaged crate owns this key. It leaves out the crate version, so a version change keeps the VT build."""
    return runpy.run_path(str(VT_KEY))["key"]()


def linux_declarations(files, context):
    """Return the shared VT build and the Linux x86_64 checks that a change can select."""
    tools = {name: {**_HOST_TOOLS, **selected} for name, selected in TOOLS.items()}
    routine = {"policy": "routine", "baseline": "none"}
    products = {
        VT: {
            # The key covers the native sources. The files are the notices and the packaging of the public archive.
            "generated": [path for path in files if path.startswith(VT_FILES)],
            "settings": {"runner": "ubuntu-24.04", "vt": vt_identity()},
            "requires": [RUNNER, BUILDER], "target": TARGET, "tools": tools[VT],
            "command": ["bash", "scripts/ci-vt-package.sh"]},
        VT_EXAMPLE: {
            "generated": sorted({*workspace_files("Cargo.lock", "crates/native", files=files), "scripts/ci-vt.py",
                                 *definition(files)}),
            "settings": {"runner": "ubuntu-24.04"}, "requires": [RUNNER], "target": TARGET,
            "tools": tools[VT_EXAMPLE], "dependencies": [VT], "verify": routine,
            "command": ["env", "CARGO_TARGET_DIR=target/ci-vt-build", "bash", "scripts/ci-check.sh",
                        "cargo", "run", "--locked", "-p", "terminal-engine-vt", "--features", "osc-context",
                        "--example", "vt"]}}
    areas = {path: owner(path) for path in files}
    shared = {name: linux_check(name, files=files) for name in set(SHARED.values())}
    defining = set(definition(files))
    for name in sorted(REUSABLE):
        inputs = [path for path, area in areas.items() if name in area.checks | area.outdates]
        command = COMMANDS.get(name)
        if name in SHARED:
            declared, common = shared[SHARED[name]]
            declared = defining.union(declared)
            inputs = [path for path in inputs if path in declared]
            command = command or common
        if name == "clients":
            # The selected SDKs are part of the recipe identity. This check declares no outputs, so the private
            # state of the inner gate never enters the bundles of this graph.
            command = ["env", f"TE_SDK_PRODUCTS={context.clients}", f"TE_SDK_STRESS={int(context.stress)}",
                       f"TE_SDK_FULL={int(context.policy in ('full', 'release'))}", *command]
        products[name] = {
            "generated": inputs,
            "settings": {"runner": "ubuntu-24.04"}, "environment": [RUN] if name == "clients" else [],
            "requires": [RUNNER], "target": "wasm32-unknown-unknown" if name == "wasm" else TARGET, "tools": tools[name],
            "dependencies": [VT] if CHECKS[name].uses_vt else [],
            "verify": {"policy": context.policy, "baseline": context.baseline} if name == "clients" else routine,
            "command": ["bash", "scripts/ci-check.sh", *command]}
    return products


def declarations(context=Context(), files=None):
    """Return the products of the whole graph. This runs no tool and prepares nothing."""
    files = tuple(tracked_files() if files is None else files)
    products = linux_declarations(files, context)
    for contributor in CONTRIBUTORS:
        added = contributor.declarations(files, context)
        if repeated := products.keys() & added.keys():
            raise ValueError(f"{contributor.__name__} declares existing products: {', '.join(sorted(repeated))}")
        products |= added
    return {name: {**product, "requires": product.get("requires") or [ANY_HOST]} for name, product in products.items()}


def local_declarations(context, products):
    """Return the declarations for this worktree or extracted source archive.

    An archive names no commit. Never invent one: leave out the products that would record it.
    """
    declared = declarations(context, local_files())
    if is_checkout():
        return declared
    bound = {name for name, product in declared.items() if product.get("commit_bound")}
    while more := {name for name, product in declared.items()
                   if name not in bound and not bound.isdisjoint(product.get("dependencies", ()))}:
        bound |= more
    if refused := sorted(bound.intersection(products)):
        raise ValueError(f"These products record a Git commit, so they need a Git checkout: {', '.join(refused)}")
    return {name: product for name, product in declared.items() if name not in bound}


@contextlib.contextmanager
def session(program=None, digest=None, store=None):
    """Yield the trusted program with this checkout as its input root. Producers get no credentials."""
    WORK.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="te-ci-") as temporary:
        environment = {name: value for name, value in os.environ.items() if name not in PRIVATE
                       and not any(secret in name.upper() for secret in ("TOKEN", "PASSWORD", "SECRET"))}
        # The checks create sockets below TMPDIR. A longer path could exceed the socket path limit.
        environment.setdefault("TMPDIR", tempfile.gettempdir())
        store = (store or STORE).absolute()
        # Isolated producers keep their compiler caches below the checkout and run in private trees below the store.
        environment |= {"TE_NATIVE_CHECKOUT": str(ROOT), "TE_GIHON_TREES": str(store / "trees"),
                        # A tool probe must never change the tools. rustup would install a missing toolchain,
                        # and its messages would become part of the identity of only the first probe.
                        "RUSTUP_AUTO_INSTALL": "0",
                        RUN: os.environ["GITHUB_RUN_ID"] if os.environ.get("GITHUB_ACTIONS") == "true" else uuid.uuid4().hex}
        gihon = Gihon(PROJECT, program, digest, store, Path(temporary).resolve(), environment)
        gihon.input_root = ROOT
        gihon.commit = source_commit()
        yield gihon


def bundle(gihon, pin, products, directory, checkpoint=False):
    """Write one closure and its product names. Return its own pin."""
    directory.mkdir(parents=True, exist_ok=True)
    return gihon.export(pin, products, directory / BUNDLE, checkpoint)["digest"]


@dataclass(frozen=True)
class Record:
    """The reusable products of an earlier run."""

    scope: str
    pin: str
    reusable: frozenset


def dependency_closure(products, selected):
    """Return selected products and every transitive dependency."""
    closure = set(selected)
    pending = list(closure)
    while pending:
        name = pending.pop()
        if name not in products:
            raise ValueError(f"No product declares: {name}")
        for dependency in products[name].get("dependencies", ()):
            if dependency not in closure:
                closure.add(dependency)
                pending.append(dependency)
    return closure


def read_records(gihon, keys, plan):
    """Return usable records in trust order. A damaged record costs only reuse."""
    records = []
    for scope in ("main", "pr"):
        pin = keys.get(scope, "").rpartition("-")[2]
        if not pin:
            continue
        directory = RECORDS / scope
        try:
            products = json.loads((directory / "products.json").read_text())
            gihon.receive(pin, products, directory / BUNDLE)
        except (OSError, ValueError, KeyError) as error:
            print(f"Cannot use the {scope} record ({error}); running its checks.")
            continue
        reusable = gihon.schedule(plan.with_name(f"{scope}.json"), base=(pin,))["reusable"]
        records.append(Record(scope, pin, frozenset(reusable)))
    return records


def schedule(selection, keys):
    """Pin the graph and prepare the artifact of the plan job. Return the request for the other jobs.

    The plan always covers the whole graph, so receipts of unselected checks stay available to later runs.
    """
    wanted = set(selection["wanted"])
    PLAN.mkdir(parents=True)
    with session() as gihon:
        products = declarations(Context(**selection["context"]))
        if unknown := wanted - products.keys():
            raise ValueError(f"No product declares: {', '.join(sorted(unknown))}")
        gihon.declare(products)
        pin = gihon.schedule(PLAN / "plan.json")["digest"]
        required = dependency_closure(products, wanted)
        records = read_records(gihon, keys, gihon.work / "plan.json")
        rebuild = set(selection["rebuild"])
        if selection["fresh"]:
            rebuild |= required - {VT}
        # Score useful work, not unrelated receipts. Keep one record: receipts from separate runs
        # can depend on different bytes. A rebuilt dependency also invalidates its dependents.
        candidates = []
        for record in records:
            clean = set(record.reusable) - rebuild
            candidates.append((record, {name for name in clean if dependency_closure(products, [name]) <= clean}))
        best, reusable = max(candidates, key=lambda candidate: (
            len(candidate[1] & required), len(candidate[1])), default=(None, set()))
        base = None
        if reusable:
            base = {"pin": bundle(gihon, best.pin, sorted(reusable), PLAN), "products": sorted(reusable)}
    run = required - reusable
    if selection.get("routing", {}).get("publish_vt"):
        run.add(VT)
    return {"bootstrap": BOOTSTRAP_IDENTITY, "plan": pin, "context": selection["context"], "scope": selection["scope"],
            "image": selection["image"],
            "wanted": sorted(wanted), "run": sorted(run), "base": base}


def receive_result(gihon, result):
    return gihon.receive(result["pin"], result["products"], RESULTS / result["artifact"] / BUNDLE)


class Incomplete(Exception):
    """A producer failed. PROGRESS is the cache key of the finished products, or empty."""

    def __init__(self, reason, progress):
        super().__init__(reason)
        self.progress = progress


def progress_key(request, slot, pin):
    """Name the plan too, so that only a partial rerun of this run finds the products."""
    return f"gihon-progress-{os.environ['GITHUB_RUN_ID']}-{request['artifact']}-{slot}-{pin}"


def save_progress(gihon, log, request, slot):
    """Export all finished products of a failed job, including those of its earlier attempts."""
    finished = checkpoints(log)
    if not finished or not request:
        return ""
    pin = finished[-1]["digest"]
    products = sorted(json.loads((gihon.store / "checkpoints" / f"{pin}.json").read_text())["artifacts"])
    shutil.rmtree(PROGRESS, ignore_errors=True)
    exported = bundle(gihon, pin, products, PROGRESS, checkpoint=True)
    (PROGRESS / "products.json").write_text(json.dumps(products) + "\n")
    return progress_key(request, slot, exported)


def read_progress(gihon, key, request, slot):
    """Return the pin of an earlier attempt as a base. Unusable products cost only time."""
    pin = key.rpartition("-")[2]
    if not request or key != progress_key(request, slot, pin):
        return []
    try:
        products = json.loads((PROGRESS / "products.json").read_text())
        return [gihon.receive(pin, products, PROGRESS / BUNDLE, checkpoint=True)["digest"]]
    except (OSError, ValueError, KeyError) as error:
        print(f"Cannot use the products of an earlier attempt ({error}); running them again.")
        return []


def run(products, slot, request=None, vt=None, progress="", capabilities=(), context=Context(), jobs=None):
    """Run these products here and export their closure. Return the result for the other jobs.

    With a request, run them as pinned by the plan job. VT comes from its own job or from the plan artifact.
    Without one, this job is the whole run. It schedules its products itself and can build VT.
    CAPABILITIES are statements of the workflow about this runner, in addition to its operating system and CPU.
    """
    if request is not None:
        verify_request(request)
    with session() as gihon:
        gihon.declare(declarations(Context(**request["context"]) if request else context))
        labels, bases = {host(), ANY_HOST, *capabilities}, []
        if request:
            plan, pin = PLAN / "plan.json", request["plan"]
            if request["base"]:
                bases.append(gihon.receive(request["base"]["pin"], request["base"]["products"], PLAN / BUNDLE)["digest"])
            if vt:
                bases.append(receive_result(gihon, vt)["digest"])
        else:
            plan = gihon.work / "plan.json"
            pin = gihon.schedule(plan, products)["digest"]
        if not request or VT in products:
            labels.add(BUILDER)
        if progress:
            bases += read_progress(gihon, progress, request, slot)
        log = gihon.work / "checkpoints"
        try:
            # Normal run validates this worker's graph, tools, isolation and foreign evidence before dispatch.
            # A separate preflight would probe the same tools twice.
            # One failed branch must not hide the result of another.
            build = gihon.execute(plan, pin, sorted(labels), products, base=bases, jobs=jobs, checkpoint_log=log,
                                  keep_going=True)
        except ValueError as error:
            raise Incomplete(str(error), save_progress(gihon, log, request, slot)) from error
        exported = bundle(gihon, build["digest"], products, RESULT)
    attempt = f"{os.environ['GITHUB_RUN_ID']}-{os.environ['GITHUB_RUN_ATTEMPT']}"
    result = {"artifact": f"gihon-{attempt}-{slot}", "pin": exported, "products": sorted(products),
              "image": os.environ.get("ImageVersion", "")}
    return result, build["diagnostics"]["products"]


def recover(pin, products, output, program=None, digest=None, store=None):
    """Create the directory OUTPUT with one entry for each of these products of a trusted build in this store."""
    with session(program, digest, store) as gihon:
        gihon.recover(pin, products, output)


def execute_local(gihon, products, capabilities=(), **controls):
    """Pin only the closure of these products and execute it on this machine. The declarations must be written."""
    plan = gihon.work / "plan.json"
    pin = gihon.schedule(plan, products)["digest"]
    return gihon.execute(plan, pin, sorted({host(), ANY_HOST, BUILDER, *capabilities}), products=products, **controls)


def require_current(gihon, context, products, build):
    """Refuse a result if its sources, tools or settings are no longer those of this worktree.

    Gihon checks the inputs of each producer when that producer ends. A user can still edit them afterward,
    while another producer runs. The finished products stay in the history, so a new run repeats only the changed ones.
    """
    gihon.commit = source_commit()
    gihon.declare(local_declarations(context, products))
    current = {name: decision["key"] for name, decision in
               gihon.run("plan", *repeated("product", products))["products"].items()}
    produced = {name: artifact["key"] for name, artifact in build["manifest"]["artifacts"].items()}
    if changed := sorted(name for name in current.keys() | produced if current.get(name) != produced.get(name)):
        raise ValueError(f"The inputs of these products changed during the run: {', '.join(changed)}. "
                         "Start the command again")


def run_local(products, context=Context(), *, program=None, digest=None, store=None, jobs=None, base=None,
              resume=None, checkpoint_log=None, inventory=None, prior_inventory=None, explain=False,
              capabilities=(), fresh=False):
    """Run products of the shared graph outside Actions. Return Gihon's own record.

    The pins of this machine's own builds stay beside the store. A later command reuses their finished products,
    also after a failure. An explicit base, resume pin or checkpoint log replaces that history.
    CAPABILITIES are statements of the user about this machine, such as a physical GPU.
    With FRESH, repeat every product and keep no history. A check of physical hardware needs this.
    With EXPLAIN, run no producer and return the decision for each product.
    """
    if fresh and (base or resume):
        raise ValueError("A fresh run cannot reuse an earlier build")
    store = (store or STORE).absolute()
    WORK.mkdir(parents=True, exist_ok=True)
    store.parent.mkdir(parents=True, exist_ok=True)
    # Producers inherit the lock, so it also covers producers that outlive a killed command.
    with locked(store.with_name(store.name + ".lock")) as lock, session(program, digest, store) as gihon:
        if os.name != "nt":
            gihon.pass_fds = (lock,)
        gihon.declare(local_declarations(context, products))
        history = store.with_name(store.name + "-history.json")
        if explain:
            return gihon.plan(base if base is not None else available_pins(gihon, history), prior_inventory, products)
        execute = partial(execute_local, gihon, capabilities=capabilities)
        if fresh or base or resume or checkpoint_log:
            build = execute(products=products, base=base, resume=resume, jobs=jobs, checkpoint_log=checkpoint_log)
        else:
            build = build_recorded(gihon, history, products, jobs, build=execute)
        if build["built"]:
            require_current(gihon, context, products, build)
        if inventory:
            gihon.inventory(inventory, products)
        return build


def recordable(request, results, available, products):
    """Return the available products whose tools a later plan job on this runner image can know."""
    foreign = {name for result in results if result["image"] != request["image"] for name in result["products"]}
    kept = set(available) & RECORDED - foreign
    while unavailable := {name for name in kept if not set(products[name].get("dependencies", ())) <= kept}:
        kept -= unavailable
    return sorted(kept)


def fan_in(request, results):
    """Combine the reused and new receipts. Return the record pin and the selected products without a receipt."""
    with session() as gihon:
        products = declarations(Context(**request["context"]))
        gihon.declare(products)
        received = []
        if request["base"]:
            received.append(gihon.receive(request["base"]["pin"], request["base"]["products"], PLAN / BUNDLE))
        # A failed job can name a result that it did not upload. Its checks then count as missing.
        received += [receive_result(gihon, result) for result in results
                     if (RESULTS / result["artifact"] / BUNDLE).is_file()]
        available = sorted({name for transfer in received for name in transfer["manifest"]["artifacts"]})
        if not available:
            return None, request["wanted"]
        merged = gihon.fan_in(PLAN / "plan.json", request["plan"],
                              list(dict.fromkeys(transfer["digest"] for transfer in received)), available)
        pin, kept = None, recordable(request, results, available, products)
        if request["scope"] and request["image"] and kept:
            directory = RECORDS / request["scope"]
            shutil.rmtree(directory, ignore_errors=True)
            pin = bundle(gihon, merged["digest"], kept, directory)
            (directory / "products.json").write_text(json.dumps(kept) + "\n")
    return pin, sorted(set(request["wanted"]) - merged["manifest"]["artifacts"].keys())
