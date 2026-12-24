"""Select and run the checks and archives of a PR, push or manual run.

This file holds the policy: which products an event requires. Selection never looks at earlier results.
ci_graph.py runs the selected products with Gihon. Only Gihon receipts for unchanged inputs can replace work.
A pull request can use the receipts of `main` and its own. `main` uses only its own, so a merge promotes nothing.

`select` applies the policy. It needs no Gihon program.
`schedule` pins the graph and decides which selected products still have to run.
`local PRODUCT[,PRODUCT...]` runs products on this machine and reuses its own finished work.
`request PRODUCT[,PRODUCT...]` pins the graph for the jobs of a workflow that a person started directly.
`run SLOT PRODUCT[,PRODUCT...]` runs products in one job. `recover DIR PRODUCT[,PRODUCT...]` extracts their files.
`fan-in` combines the receipts and fails if a selected product has none.
"""

import argparse
from dataclasses import asdict
import json
import os
from pathlib import Path
import subprocess

import ci_preflight
import native_platforms
from products import BROWSER_SCOPES, CHECKS, CONTRACTS, REUSABLE, ROUTINE, Context, owner

SELECTION = Path("target/gihon-ci/selection.json")
VT_PRODUCTS = frozenset({"vt", "vt_example"})
METAL = "gpu_metal"  # A hosted compile and link. The physical GPU check has its own trusted dispatch.
ARCHIVES = "browser_archives"


def affected(paths):
    """Use the union of both sides of every change, including moves and deletions."""
    return set().union(*(owner(path).checks for path in paths))


def git(*args):
    return subprocess.check_output(["git", *args])


def manual_mode(payload):
    # A dispatch without inputs uses the declared default, full.
    return payload.get("inputs", {}).get("mode") or "full"


def plan(event, payload):
    """Return the checks that this event requires and the reason. `vt` only makes the shared build available."""
    if event == "workflow_dispatch":
        mode = manual_mode(payload)
        if mode in ("prebuild-vt", "prebuild-browser", "platform"):
            if payload["ref"] not in ("main", "refs/heads/main") or payload["repository"]["fork"]:
                raise ValueError(f"Mode {mode} requires the upstream main branch")
            if mode == "platform":
                # privacy and release add only build-free tests in the plan job.
                return {"platforms", "privacy", "release"}, "Platform-only companion to a local release"
            if mode == "prebuild-browser":
                return BROWSER_SCOPES | {"browser"}, "Prepare only the browser compiler and tool caches"
            return {"vt"}, "Prepare only the Linux CI dependency"
        if mode == "linux":
            return ROUTINE, "Manual validation"
        if mode == "release":
            # The release builds and checks the browser archives instead.
            return ROUTINE - BROWSER_SCOPES - {"browser"} | {"platforms", "archives"}, "Release validation"
        return ROUTINE | {"platforms"}, "Manual validation"
    if event == "pull_request":
        base = payload["pull_request"]["base"]["sha"]
    elif event == "push":
        base = payload["before"]
        # A merge requires the same checks as its PR. Results of the PR do not count here.
    else:
        raise ValueError(f"Unexpected CI event: {event}")
    try:
        # The checkout has two generations. Multi-commit pushes can lack the old tip.
        diff = git("diff", "--no-renames", "--name-only", "-z", base, "HEAD", "--")
    except subprocess.CalledProcessError:
        return ROUTINE, "Base unavailable: run all Linux checks"
    paths = os.fsdecode(diff).split("\0")[:-1]
    return affected(paths), f"{len(paths)} changed paths"


def required(checks, intel=False):
    """Return the products of the graph that prove these checks."""
    wanted = set(checks & (REUSABLE | {"vt"}))
    if "vt" in wanted or any(CHECKS[name].uses_vt for name in wanted):
        wanted |= VT_PRODUCTS - {"vt"}  # No check can use a VT archive that an independent program cannot link.
    # The source job makes the complete source archive, so the plan job does not repeat its inventory.
    wanted |= ci_preflight.selection(checks - {"source"})
    if "platforms" in checks:
        wanted |= native_platforms.checks("platforms", intel) | {METAL}
    if "archives" in checks:
        wanted.add(ARCHIVES)
    return wanted


def graph_context(event, payload):
    """Name the policy and baselines of the SDK gate and the archive settings. They are part of the receipts."""
    mode = manual_mode(payload) if event == "workflow_dispatch" else ""
    if mode == "full":
        return Context(policy="full")
    if mode != "release":
        return Context()
    inputs = payload["inputs"]
    baselines = {name: inputs.get(f"native_baseline_{name}_sha256") or "" for name in ("first", "latest")}
    bootstrap = str(inputs.get("native_bootstrap") or False).lower()
    return Context(policy="release", release=True,
                   baseline=json.dumps(baselines | {"bootstrap": bootstrap}, sort_keys=True))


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
    checks, reason = plan(event, payload)
    intel = str((payload.get("inputs") or {}).get("intel_macos")).lower() == "true"
    prebuild = event == "workflow_dispatch" and manual_mode(payload) == "prebuild-vt"
    SELECTION.parent.mkdir(parents=True, exist_ok=True)
    SELECTION.write_text(json.dumps({
        "wanted": sorted(required(checks, intel)), "context": asdict(graph_context(event, payload)),
        "scope": record_scope(event, payload, repo, env["GITHUB_REF"]), "image": env.get("ImageVersion", ""),
        # "Re-run all jobs" and manual runs are explicit requests for fresh results.
        "fresh": event == "workflow_dispatch" or env["GITHUB_RUN_ATTEMPT"] != "1",
        "rebuild": sorted(VT_PRODUCTS) if prebuild else []}))
    outputs(image=env.get("ImageVersion", ""))
    summarize(reason, "Selected: " + ", ".join(sorted(checks)) if checks else "No compilation needed.")


def schedule():
    selection = json.loads(SELECTION.read_text())
    keys = {"main": os.environ.get("RECORD_MAIN", ""),
            # Only a PR of this repository can use its own record.
            "pr": os.environ.get("RECORD_PR", "") if selection["scope"] == "pr" else ""}
    request = pin(selection, keys)
    run = set(request["run"])
    outputs(request=request, **jobs(run))
    reused = sorted(set(request["wanted"]) - run)
    summarize("Reused receipts for unchanged inputs: " + (", ".join(reused) or "none"),
              "To run: " + (", ".join(sorted(run)) or "none"))


def pin(selection, keys):
    import ci_graph
    return ci_graph.schedule(selection, keys) | {"artifact": f"ci-plan-{os.environ['GITHUB_RUN_ATTEMPT']}"}


def jobs(run):
    """Return the workflow outputs that start the jobs of these products."""
    def listed(products):
        return ",".join(sorted(run & products))

    # The plan job itself runs the build-free checks. The fan-in requires their receipts like all others.
    preflight = {name for name in run if name.startswith(ci_preflight.PREFIX)}
    return {"groups": listed(CONTRACTS), "browser_scope": listed(BROWSER_SCOPES), "vt": listed(VT_PRODUCTS),
            "preflight": listed(preflight), **{name: name in run for name in ("clients", "gpu", "source")},
            "platforms": bool(run & (native_platforms.CHECKS.keys() | {METAL})), "archives": ARCHIVES in run}


def direct_context():
    """Return the settings of a workflow that a person started directly."""
    return Context(**json.loads(os.environ.get("CI_CONTEXT") or "{}"))


def request(products):
    """Pin the graph for the jobs of a direct manual run. It reuses and saves no receipts of other runs."""
    outputs(request=pin({"wanted": products, "context": asdict(direct_context()), "scope": "",
                         "image": os.environ.get("ImageVersion", ""), "fresh": True, "rebuild": []}, {}))


def run(slot, products, capabilities):
    import ci_graph
    request = json.loads(os.environ.get("CI_REQUEST") or "null")
    vt = json.loads(os.environ.get("CI_VT") or "null")
    try:
        result, decisions = ci_graph.run(products, slot, request, vt, os.environ.get("CI_PROGRESS", ""), capabilities,
                                         direct_context())
    except ci_graph.Incomplete as error:
        outputs(progress=error.progress)
        raise SystemExit(f"::error::{error}") from error
    outputs(result=result, artifact=result["artifact"])
    summarize("\n".join(f"- {name}: {decision['action']}" + (
        f", {decision['producer_ns'] / 1e9:.0f} s" if decision["producer_ns"] is not None else "")
        for name, decision in sorted(decisions.items())))


def local(products):
    import ci_graph
    build = ci_graph.run_local(products, direct_context())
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
    commands.add_parser("request").add_argument("products", type=product_list)
    commands.add_parser("local").add_argument("products", type=product_list)
    command = commands.add_parser("recover")
    command.add_argument("output", type=Path)
    command.add_argument("products", type=product_list)
    commands.add_parser("fan-in")
    args = parser.parse_args()
    if args.command == "run":
        run(args.slot, args.products, args.capability)
    elif args.command in ("request", "local"):
        {"request": request, "local": local}[args.command](args.products)
    elif args.command == "recover":
        import ci_graph
        ci_graph.recover(json.loads(os.environ["CI_RESULT"])["pin"], args.products, args.output)
    else:
        {"select": select, "schedule": schedule, "fan-in": fan_in}[args.command]()


if __name__ == "__main__":
    main()
