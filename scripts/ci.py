"""Select and run the checks and archives of a PR, push or manual run.

This file holds the policy: which products an event requires. Selection never looks at earlier results.
ci_graph.py runs the selected products with Gihon. Only Gihon receipts for unchanged inputs can replace work.

`select` applies the policy. It needs no Gihon program.
`schedule` pins the graph and decides which selected products still have to run.
`local PRODUCT[,PRODUCT...]` runs products on this machine and reuses its own finished work.
`run SLOT PRODUCT[,PRODUCT...]` runs products in one job. `recover DIR PRODUCT[,PRODUCT...]` extracts their files.
`fan-in` combines the receipts and fails if a selected product has none.
"""

import argparse
from dataclasses import asdict, replace
import json
import os
from pathlib import Path
import re
import subprocess

import ci_preflight
import native_platforms
import validation_policy
from products import BROWSER_SCOPES, CHECKS, CONTRACTS, REUSABLE, ROUTINE, Context, owner

SELECTION = Path("target/gihon-ci/selection.json")
VT_PRODUCTS = frozenset({"vt", "vt_example"})
METAL = "gpu_metal"  # A hosted compile and link. The physical GPU check has its own trusted dispatch.
ARCHIVES = "browser_archives"
_UNREAD = object()


def affected(paths):
    """Use the union of both sides of every change, including moves and deletions."""
    return set().union(*(owner(path).checks for path in paths))


def git(*args):
    return subprocess.check_output(["git", *args])


def changed_paths(base):
    """Fetch at most one missing base object. A failed bounded fetch broadens validation."""
    if not base:
        return None
    try:
        diff = git("diff", "--no-renames", "--name-only", "-z", base, "HEAD", "--")
    except subprocess.CalledProcessError:
        if not re.fullmatch(r"[0-9a-f]{40}", base) or base == "0" * 40:
            return None
        try:
            subprocess.run(["git", "fetch", "--no-tags", "--depth=1", "origin", base],
                           check=True, timeout=30, env={**os.environ, "GIT_TERMINAL_PROMPT": "0"})
            diff = git("diff", "--no-renames", "--name-only", "-z", base, "HEAD", "--")
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
            return None
    return os.fsdecode(diff).split("\0")[:-1]


def event_paths(event, payload):
    if event == "pull_request":
        return changed_paths(payload["pull_request"]["base"]["sha"])
    if event == "merge_group":
        # The merge queue supplies the whole group base, not the last commit's parent.
        return changed_paths(payload["merge_group"]["base_sha"])
    if event == "push":
        return changed_paths(payload.get("before"))
    raise ValueError(f"Unexpected CI event: {event}")

def vt_changed(paths):
    import ci_graph
    inputs = set(ci_graph.declarations()["vt"]["generated"])
    return bool(inputs.intersection(paths)) or any(path.startswith("crates/native/") for path in paths)


def plan(event, payload, paths=_UNREAD):
    """Select validation; only verified exact integrated-tree coverage can suppress a push replay."""
    if event == "workflow_dispatch":
        return validation_policy.manual(payload)[0], "Manual validation"
    if paths is _UNREAD:
        paths = event_paths(event, payload)
    if paths is None:
        return ROUTINE | {"workflows"}, "Base unavailable: require all Linux checks"
    if event == "push" and validation_policy.trusted_main(payload):
        from integration_proof import verified_integration
        if verified_integration(payload.get("before"), payload.get("after")):
            # Publishing the exact VT archive is a separate, isolated write-side responsibility.
            return ({"vt"} if vt_changed(paths) else set()), "Verified exact integrated-tree coverage"
    checks = affected(paths)
    if validation_policy.workflow_checks(paths):
        checks.add("workflows")
    return checks, f"{len(paths)} changed paths"


def required(checks, intel=False):
    """Return the products of the graph that prove these checks."""
    checks = set(checks)
    wanted = set(checks & (REUSABLE | {"vt", "gpu_metal", "gpu_dx12", "gpu_hardware_metal"}
                           | native_platforms.CHECKS.keys()))
    if "vt" in wanted or any(CHECKS[name].uses_vt for name in wanted if name in CHECKS):
        wanted |= VT_PRODUCTS - {"vt"}  # No check can use a VT archive that an independent program cannot link.
    # The source job makes the complete source archive, so the plan job does not repeat its inventory.
    wanted |= ci_preflight.selection(checks) - {ci_preflight.PREFIX + "source"}
    if "platforms" in checks:
        wanted |= native_platforms.checks("platforms", intel) | {METAL}
    if "archives" in checks:
        wanted.add(ARCHIVES)
    return wanted


def graph_context(event, payload, paths=None):
    """Settings change receipt identity; wrapper-only changes avoid unrelated SDK installations."""
    mode = validation_policy.mode(payload) if event == "workflow_dispatch" else ""
    inputs = payload.get("inputs") or {}
    full = mode in ("full", "release") or mode == "native" and (inputs.get("native_scope") or "full") in ("full", "full-clients")
    clients = "all"
    if paths:
        selected = [path for path in paths if "clients" in owner(path).checks]
        wrappers = {path.split("/")[2] for path in selected if path.startswith("crates/bindings/")
                    and len(path.split("/")) > 3 and path.split("/")[2] in (
                        "csharp", "go", "kotlin", "python", "swift", "typescript")}
        if selected and all(any(path.startswith(f"crates/bindings/{name}/") for name in wrappers) for path in selected):
            clients = ",".join(sorted(wrappers))
    # An unknown diff can contain a lifecycle change.
    stress = full or (event != "workflow_dispatch" and paths is None) or any(
        path.startswith(("crates/bindings/src/", "crates/c/")) for path in paths or ())
    archive_release = mode == "release" or validation_policy.boolean(inputs.get("archive_release"))
    context = Context(policy="release" if mode == "release" else "full" if full else "routine",
                      clients="all" if full else clients, stress=stress,
                      glibc=inputs.get("glibc") or "2.28", release=archive_release)
    if mode == "release":
        baselines = {name: inputs.get(f"native_baseline_{name}_sha256") or "" for name in ("first", "latest")}
        bootstrap = str(validation_policy.boolean(inputs.get("native_bootstrap"))).lower()
        context = replace(context, baseline=json.dumps(baselines | {"bootstrap": bootstrap}, sort_keys=True))
    return context


def record_scope(event, payload, repo, ref):
    """Return the cache scope whose record this run can replace. A fork writes none."""
    if event == "pull_request":
        head = payload["pull_request"]["head"]["repo"] or {}
        return "pr" if head.get("full_name") == repo and not payload["repository"]["fork"] else ""
    return "main" if ref == "refs/heads/main" and not payload["repository"]["fork"] else ""


def outputs(**values):
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        for name, value in values.items():
            text = value if isinstance(value, str) else json.dumps(value, separators=(",", ":"))
            print(f"{name}={text}", file=output)


def summarize(*lines):
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
        print("\n\n".join(lines) + "\n", file=summary)


def select():
    env = os.environ
    event, repo = env["GITHUB_EVENT_NAME"], env["GITHUB_REPOSITORY"]
    payload = json.loads(Path(env["GITHUB_EVENT_PATH"]).read_text())
    paths = event_paths(event, payload) if event != "workflow_dispatch" else None
    checks, reason = plan(event, payload, paths)
    inputs = payload.get("inputs") or {}
    routing = validation_policy.manual(payload)[1] if event == "workflow_dispatch" else {}
    intel = validation_policy.boolean(inputs.get("intel_macos"))
    # A trusted main push publishes each VT that it builds. Changed inputs require one, also with a reused receipt.
    publisher = event == "push" and validation_policy.trusted_main(payload)
    routing.update(vt_publisher=publisher,
                   publish_vt=publisher and bool(checks) and (paths is None or vt_changed(paths)))
    wanted = sorted(required(checks, intel))
    evidence = validation_policy.evidence_products(validation_policy.mode(payload), wanted) \
        if event == "workflow_dispatch" else set()
    SELECTION.parent.mkdir(parents=True, exist_ok=True)
    SELECTION.write_text(json.dumps({
        "wanted": wanted, "context": asdict(graph_context(event, payload, paths)), "routing": routing,
        "scope": record_scope(event, payload, repo, env["GITHUB_REF"]), "image": env.get("ImageVersion", ""),
        # "Re-run all jobs" is also an explicit request for fresh results.
        "fresh": validation_policy.boolean(inputs.get("fresh")) or env["GITHUB_RUN_ATTEMPT"] != "1",
        "rebuild": sorted(evidence)}))
    if routing.get("native_pinned"):
        routing.update(validation_policy.native_matrices({"native_macos_arm64"}, routing["apple_runner"]))
        routing["worker_plan"] = [{"capabilities": ["macos-arm64"], "products": ["native_macos_arm64"],
                                   "source": routing["release_sha"], "historical": True}]
    outputs(image=env.get("ImageVersion", ""), products=",".join(wanted), empty=not wanted,
            workflows="workflows" in checks, **routing)
    summarize(reason, "Selected: " + ", ".join(sorted(checks)) if checks else "No compilation needed.")


def schedule():
    selection = json.loads(SELECTION.read_text())
    keys = {"main": os.environ.get("RECORD_MAIN", ""),
            # Only a PR of this repository can use its own record.
            "pr": os.environ.get("RECORD_PR", "") if selection["scope"] == "pr" else ""}
    request = pin(selection, keys)
    run = set(request["run"])
    routing = selection.get("routing", {})
    outputs(request=request, **jobs(run, routing))
    reused = sorted(set(request["wanted"]) - run)
    summarize("Reused receipts for unchanged inputs: " + (", ".join(reused) or "none"),
              "To run: " + (", ".join(sorted(run)) or "none"))


def pin(selection, keys):
    import ci_graph
    return ci_graph.schedule(selection, keys) | {"artifact": f"ci-plan-{os.environ['GITHUB_RUN_ATTEMPT']}"}


def jobs(run, routing=None):
    """Translate selected graph products into workflow slots, failing on unknown execution products."""
    run = set(run)
    routing = routing or {}
    def listed(products):
        return ",".join(sorted(run & products))

    native = run & native_platforms.CHECKS.keys()
    preflight = {name for name in run if name.startswith(ci_preflight.PREFIX)}
    import ci_graph
    workers = validation_policy.worker_plan(run, ci_graph.declarations())
    return {"groups": listed(CONTRACTS), "browser_scope": listed(BROWSER_SCOPES), "vt": listed(VT_PRODUCTS),
            "preflight": listed(preflight), **{name: name in run for name in ("clients", "gpu", "source")},
            "platforms": bool(native), "archives": ARCHIVES in run,
            "native_scope": routing.get("native_scope", ""), "native_pinned": routing.get("native_pinned", False),
            "portable_backends": [backend for backend in ("metal", "dx12") if f"gpu_{backend}" in run],
            "hardware": "gpu_hardware_metal" in run, "publish_vt": routing.get("vt_publisher", False) and "vt" in run,
            **validation_policy.native_matrices(native, routing.get("apple_runner", "blacksmith")),
            "worker_plan": workers,
            **{name: routing.get(name, default) for name, default in (
                ("archive_release", False), ("glibc", "2.28"), ("apple_runner", "blacksmith"), ("release_sha", ""))}}


def run(slot, products, capabilities):
    import ci_graph
    request = json.loads(os.environ.get("CI_REQUEST") or "null")
    vt = json.loads(os.environ.get("CI_VT") or "null")
    try:
        result, decisions = ci_graph.run(products, slot, request, vt, os.environ.get("CI_PROGRESS", ""), capabilities)
    except ci_graph.Incomplete as error:
        outputs(progress=error.progress)
        raise SystemExit(f"::error::{error}") from error
    outputs(result=result, artifact=result["artifact"])
    summarize("\n".join(f"- {name}: {decision['action']}" + (
        f", {decision['producer_ns'] / 1e9:.0f} s" if decision["producer_ns"] is not None else "")
        for name, decision in sorted(decisions.items())))


def local(products):
    import ci_graph
    build = ci_graph.run_local(products)
    for name, decision in sorted(build["diagnostics"]["products"].items()):
        print(f"{name}: {decision['action']}")


def job_results(needs):
    """Return the results in the `result*` outputs of all jobs. A called workflow passes a list with gaps."""
    values = [json.loads(value) for job in needs.values() for name, value in job["outputs"].items()
              if name.startswith("result") and value]
    return [result for value in values for result in (value if isinstance(value, list) else [value]) if result]


def fan_in():
    import ci_graph
    # GitHub keeps the outputs of jobs that a partial rerun skips.
    request = json.loads(os.environ["CI_REQUEST"])
    pin, missing = ci_graph.fan_in(request, job_results(json.loads(os.environ["CI_NEEDS"])))
    if pin:
        outputs(record=f"gihon-ci-{request['scope']}-{request['image']}-{pin}")
    if missing:
        raise SystemExit("::error::No receipt for: " + ", ".join(missing))


def product_list(value):
    """Workflows build these lists from conditions, which can leave empty entries."""
    products = [name.strip() for name in value.split(",") if name.strip()]
    if not products:
        raise argparse.ArgumentTypeError("name at least one product")
    return products


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("select")
    commands.add_parser("schedule")
    command = commands.add_parser("run")
    command.add_argument("slot")
    command.add_argument("products", type=product_list)
    command.add_argument("--capability", action="append", default=[], help="a fact about this runner, such as zig")
    commands.add_parser("local").add_argument("products", type=product_list)
    command = commands.add_parser("recover")
    command.add_argument("output", type=Path)
    command.add_argument("products", type=product_list)
    commands.add_parser("fan-in")
    args = parser.parse_args()
    if args.command == "run":
        run(args.slot, args.products, args.capability)
    elif args.command == "local":
        local(args.products)
    elif args.command == "recover":
        import ci_graph
        ci_graph.recover(json.loads(os.environ["CI_RESULT"])["pin"], args.products, args.output)
    else:
        {"select": select, "schedule": schedule, "fan-in": fan_in}[args.command]()


if __name__ == "__main__":
    main()
