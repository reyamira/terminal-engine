"""Select and run the Linux checks of a PR, push or manual run.

This file holds the policy: which checks an event requires, and when a merge accepts the checks of its PR.
ci_graph.py runs the selected checks with Gihon and reuses receipts for unchanged inputs.

`select` applies the policy. It needs no Gihon program.
`schedule` pins the graph and decides which selected checks still have to run.
`run SLOT PRODUCT[,PRODUCT...]` runs products in one job. `vt-archive DIR` extracts the public VT archive.
`fan-in` combines the receipts and fails if a selected check has none.
"""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess

from ci_evidence import LOOKUP_ERRORS, WORKFLOW, api, git, pr_runs
from products import BROWSER_SCOPES, CHECKS, CONTRACTS, REUSABLE, ROUTINE, owner

SELECTION = Path("target/gihon-ci/selection.json")


def affected(paths):
    """Use the union of both sides of every change, including moves and deletions."""
    return set().union(*(owner(path).checks for path in paths))


def outdated(paths):
    """Checks whose earlier result these changes outdate.

    Selection skips some checks although their job compiles the changed path, such as the SDKs for src/.
    Reuse is stricter, so an old result never stands in for a job that would compile newer sources.
    The Gihon inputs of each check come from the same areas.
    """
    return affected(paths).union(*(owner(path).outdates for path in paths))


def uses_vt(checks):
    return any(CHECKS[name].uses_vt for name in checks & ROUTINE)


def verified_merge(repo, before, parents, tree):
    """Return (PR number, branch, URL) of a successful same-repo PR run on this precise merge result."""
    if len(parents) != 2 or parents[0] != before:
        return None
    head = parents[1]
    try:
        runs = api(f"repos/{repo}/actions/workflows/ci.yml/runs?event=pull_request&head_sha={head}&per_page=10")
        for run in runs["workflow_runs"]:
            if (run["event"] != "pull_request" or run["head_sha"] != head
                    or not run["head_repository"] or run["head_repository"]["full_name"] != repo
                    or run["path"] != WORKFLOW):
                continue
            # Don't search past a newer failure or pending run for the same head.
            if run["status"] != "completed" or run["conclusion"] != "success":
                return None
            match = re.fullmatch(r"PR #(\d+) / ([0-9a-f]{40})", run["display_title"])
            if not match:
                return None
            # Actions reports the PR branch head, not the synthetic commit it tested.
            # Resolve that commit on GitHub; never download code or artifacts from a PR.
            tested = api(f"repos/{repo}/git/commits/{match[2]}")
            if tested["tree"]["sha"] == tree and [p["sha"] for p in tested["parents"]] == parents:
                return int(match[1]), run["head_branch"], run["html_url"]
            return None
    except LOOKUP_ERRORS as error:
        print(f"Cannot establish PR coverage ({error}); running push checks.")
    return None


def executed(run):
    """Map each reusable check to its conclusion in this run. A skipped job proves nothing."""
    results = {}
    for name, check in CHECKS.items():
        job = run.jobs.get(check.job)
        if not job or job["conclusion"] in ("skipped", "cancelled"):
            continue
        # A job with scopes runs only the checks that its plan selected. Its step records them.
        if check.scopes and not any(step["name"].startswith(check.scopes)
                                    and name in step["name"].removeprefix(check.scopes).split(",")
                                    for step in job["steps"]):
            continue
        results[name] = job["conclusion"]
    return results


def used_main_inputs(run, check):
    """Whether the job shows that it used no cache that only the PR wrote. A missing step shows nothing."""
    declared = CHECKS[check]
    skipped = {step["name"] for step in run.jobs[declared.job]["steps"] if step["conclusion"] == "skipped"}
    return set(declared.pr_caches) <= skipped


def merge_evidence(checks, repo, number, branch):
    """Return the checks that executed jobs of this merged PR already passed on content equivalent to this checkout.

    `main` never reads Gihon receipts, caches or artifacts of a PR. It relies only on job results that GitHub recorded.
    Compare this checkout directly with the merge that executed the job, never through a run that skipped it.
    The rest of that run can have failed. A change to CI itself selects every check, so it reuses nothing.
    """
    pending = set(checks & REUSABLE)
    proven = set()
    try:
        for run in pr_runs(repo, number, branch) if pending else ():
            results = {check: result for check, result in executed(run).items() if check in pending}
            if not results:
                continue
            for check in results.keys() - outdated(run.changed):
                # The newest result on equivalent content decides. Don't search past a failure.
                pending.remove(check)
                if results[check] != "success" or not used_main_inputs(run, check):
                    continue
                # Independent consumers use the client baseline, so it must remain available.
                artifact = CHECKS[check].artifact
                if artifact and not run.artifact(artifact + run.commit):
                    continue
                proven.add(check)
            if not pending:
                break
    except LOOKUP_ERRORS as error:
        print(f"Cannot establish earlier PR results ({error}); running the remaining checks.")
    return proven


def manual_mode(payload):
    # A dispatch without inputs uses the declared default, full.
    return payload.get("inputs", {}).get("mode") or "full"


def plan(event, payload, repo):
    """Return the checks that this event requires and the reason. `vt` only makes the shared build available."""
    if event == "workflow_dispatch":
        mode = manual_mode(payload)
        if mode in ("prebuild-vt", "prebuild-browser", "platform"):
            if payload["ref"] not in ("main", "refs/heads/main") or payload["repository"]["fork"]:
                raise ValueError(f"Mode {mode} requires the upstream main branch")
            if mode == "platform":
                # privacy and release add only plan-job tests, never a build.
                return {"platforms", "privacy", "release"}, "Platform-only companion to a local release"
            if mode == "prebuild-browser":
                return BROWSER_SCOPES | {"browser"}, "Prepare only the browser compiler and tool caches"
            return {"vt"}, "Prepare only the Linux CI dependency"
        if mode == "linux":
            return ROUTINE, "Manual validation"
        if mode == "release":
            # The release builds and checks the browser archives instead.
            return ROUTINE - BROWSER_SCOPES - {"browser"} | {"platforms"}, "Release validation"
        return ROUTINE | {"platforms"}, "Manual validation"
    proof = None
    if event == "pull_request":
        base = payload["pull_request"]["base"]["sha"]
    elif event == "push":
        base = payload["before"]
        tree, *parents = git("show", "-s", "--format=%T %P", "HEAD").decode().split()
        proof = verified_merge(repo, base, parents, tree)
    else:
        raise ValueError(f"Unexpected CI event: {event}")
    try:
        # The checkout has two generations. Multi-commit pushes can lack the old tip.
        diff = git("diff", "--no-renames", "--name-only", "-z", base, "HEAD", "--")
    except subprocess.CalledProcessError:
        return ROUTINE, "Base unavailable: run all Linux checks"
    paths = os.fsdecode(diff).split("\0")[:-1]
    checks = affected(paths)
    if not proof:
        return checks, f"{len(paths)} changed paths"
    # A successful run can contain skipped jobs. Require an executed result for each check.
    # The remaining checks run in the plan job, so the successful run always executed them.
    number, branch, url = proof
    remaining = (checks & REUSABLE) - merge_evidence(checks, repo, number, branch)
    reason = f"Identical merge tree and parents: [successful PR validation]({url})"
    if remaining:
        reason += "\n\nRepeating the checks that no executed PR job with trusted inputs proves."
    # Keep a current VT build in the record of main after a relevant merge. Never build for docs alone.
    if uses_vt(checks) and not uses_vt(remaining):
        remaining.add("vt")
    return remaining, reason


def client_verification(event, payload):
    """Name the policy and baselines of the SDK gate. They are part of its receipt."""
    mode = manual_mode(payload) if event == "workflow_dispatch" else ""
    if mode not in ("full", "release"):
        return {"policy": "routine", "baseline": "none"}
    if mode == "full":
        return {"policy": "full", "baseline": "none"}
    inputs = payload["inputs"]
    baselines = {name: inputs.get(f"native_baseline_{name}_sha256") or "" for name in ("first", "latest")}
    bootstrap = str(inputs.get("native_bootstrap") or False).lower()
    return {"policy": "release", "baseline": json.dumps(baselines | {"bootstrap": bootstrap}, sort_keys=True)}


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
    checks, reason = plan(event, payload, repo)
    graph = checks & (REUSABLE | {"vt"})
    SELECTION.parent.mkdir(parents=True, exist_ok=True)
    SELECTION.write_text(json.dumps({
        "wanted": sorted(graph), "clients": client_verification(event, payload),
        "scope": record_scope(event, payload, repo, env["GITHUB_REF"]), "image": env.get("ImageVersion", ""),
        # "Re-run all jobs" and manual runs are explicit requests for fresh results.
        "fresh": event == "workflow_dispatch" or env["GITHUB_RUN_ATTEMPT"] != "1",
        "rebuild": ["vt"] if event == "workflow_dispatch" and manual_mode(payload) == "prebuild-vt" else []}))
    outputs(graph=bool(graph), image=env.get("ImageVersion", ""), **{name: name in checks for name in ("browser", "clients", "platforms", "privacy", "release")})
    summarize(reason, "Selected: " + ", ".join(sorted(checks)) if checks else "No compilation needed.")


def schedule():
    import ci_graph
    selection = json.loads(SELECTION.read_text())
    keys = {"main": os.environ.get("RECORD_MAIN", ""),
            # Only a PR of this repository can use its own record.
            "pr": os.environ.get("RECORD_PR", "") if selection["scope"] == "pr" else ""}
    request = ci_graph.schedule(selection, keys)
    request["artifact"] = f"ci-plan-{os.environ['GITHUB_RUN_ATTEMPT']}"
    run = set(request["run"])
    outputs(request=request, groups=",".join(sorted(run & CONTRACTS)), browser_scope=",".join(sorted(run & BROWSER_SCOPES)),
            **{name: name in run for name in ("clients", "gpu", "source", "vt")}, any=bool(run))
    reused = sorted(set(request["wanted"]) - run)
    summarize("Reused receipts for unchanged inputs: " + (", ".join(reused) or "none"),
              "To run: " + (", ".join(sorted(run)) or "none"))


def run(slot, products):
    import ci_graph
    request = json.loads(os.environ.get("CI_REQUEST") or "null")
    vt = json.loads(os.environ.get("CI_VT") or "null")
    result, decisions = ci_graph.run(products, slot, request, vt)
    outputs(result=result, artifact=result["artifact"])
    summarize("\n".join(f"- {name}: {decision['action']}" + (
        f", {decision['producer_ns'] / 1e9:.0f} s" if decision["producer_ns"] is not None else "")
        for name, decision in sorted(decisions.items())))


def fan_in():
    import ci_graph
    # Each job passes its result as an output. GitHub keeps the outputs of jobs that a partial rerun skips.
    needs = json.loads(os.environ["CI_NEEDS"])
    results = [json.loads(job["outputs"]["result"]) for job in needs.values() if job["outputs"].get("result")]
    request = json.loads(needs["plan"]["outputs"]["request"])
    pin, missing = ci_graph.fan_in(request, results)
    if pin:
        outputs(record=f"gihon-ci-{request['scope']}-{request['image']}-{pin}")
    if missing:
        raise SystemExit("::error::No receipt for: " + ", ".join(missing))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("select")
    commands.add_parser("schedule")
    command = commands.add_parser("run")
    command.add_argument("slot")
    command.add_argument("products", type=lambda value: value.split(","))
    commands.add_parser("vt-archive").add_argument("output", type=Path)
    commands.add_parser("fan-in")
    args = parser.parse_args()
    if args.command == "run":
        run(args.slot, args.products)
    elif args.command == "vt-archive":
        import ci_graph
        ci_graph.recover_vt(json.loads(os.environ["CI_RESULT"]), args.output)
    else:
        {"select": select, "schedule": schedule, "fan-in": fan_in}[args.command]()


if __name__ == "__main__":
    main()
