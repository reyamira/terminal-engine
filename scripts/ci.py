"""Select Linux checks for a PR or push. Manual validation never reuses a PR."""

import json
import os
from pathlib import Path
import re
import subprocess

from ci_evidence import LOOKUP_ERRORS, SDK_JOB, WORKFLOW, api, git, pr_runs


CONTRACTS = {"core", "remote", "bindings", "operations"}
ROUTINE = CONTRACTS | {"source", "gpu", "clients", "browser", "privacy", "release"}

# The jobs whose success a later run of the same PR can reuse. Plan-job checks always run.
CONTRACT_JOB = "contracts / Selected engine, remote, binding and operation contracts"
CONTRACT_STEP = "Run the selected contracts: "
REUSABLE_JOBS = {"source": "portable / Independent source consumer",
                 "gpu": "gpu / vulkan / native compile and link", "clients": SDK_JOB}
REUSABLE = CONTRACTS | REUSABLE_JOBS.keys()
# Each of these steps runs only if its job used a cache that only the PR wrote.
VT_JOB = "Build shared Linux Ghostty VT"
PR_VT_STEP = "Note a VT build cached only by this PR"
PR_SDK_STEP = "Restore PR SDK compiler cache"
# The SDK job neither compiles, packages nor runs these paths.
SDK_UNRELATED = (
    "docs/", "website/", "README.md", ".gitignore", "tests/", "fuzz/", "examples/",
    "crates/operations/src/", "crates/wasm/", "crates/node/",
    "scripts/check-behavior.sh", "scripts/check-gpu-portability.sh", ".github/workflows/behavior.yml",
    ".github/workflows/gpu-portability.yml", ".github/workflows/browser-artifacts.yml",
)

# Scripts with exactly known consumers. They never reach the directory rules below.
# "release" means the plan job runs scripts/test-release-tools.py. No PR build executes
# the release driver, its trust checks or the local producers.
OWNERS = dict.fromkeys((
    ".github/workflows/sign-local.yml",
    "scripts/release.py", "scripts/local_release.py", "scripts/ci-local.py",
    "scripts/local_handoff.py", "scripts/verify_local_release.py",
    "scripts/local_browser.py", "scripts/local-browser.sh",
    "scripts/local_native_inputs.py", "scripts/local_native_source.py", "scripts/local-native.sh",
    "scripts/local-native-container.sh", "scripts/local-native.Dockerfile",
    "scripts/check-release.sh", "scripts/check-api.py", "scripts/check-api-test.py",
    "scripts/api_surface.py", "scripts/prepare-registry.sh", "scripts/check-path-reproducibility.py",
    "scripts/package-tools.sh", "scripts/install-native-sdk.sh",
    "scripts/test-release-tools.py",
), {"release"}) | {
    # The hosted source job and the local release run the same package and consumer check.
    **dict.fromkeys(("scripts/check-source-consumer.sh", "scripts/package-source.sh",
                     "scripts/source_inventory.py"), {"source"}),
    # Release helpers that builds also execute.
    "scripts/browser_package.py": {"browser", "clients", "release"},
    "scripts/build_lock.py": {"clients", "release"},
    "scripts/native-build-env.sh": CONTRACTS | {"browser", "clients", "release"},
    "scripts/release_versions.py": {"browser", "clients", "release", "source"},
    "scripts/native_distributions.py": {"clients", "release"},
    "scripts/native_package.py": {"clients", "privacy", "release"},
    "scripts/artifact_privacy.py": {"privacy"},
    "scripts/artifact_sensitive.py": {"privacy"},
    "scripts/test-artifact-privacy.py": {"privacy"},
    "scripts/test-artifact-sensitive.py": {"privacy"},
}


def affected(paths):
    """Use the union of both sides of every change, including moves and deletions."""
    checks = set()
    for path in paths:
        if path.startswith(("docs/", "website/")) or path in (".gitignore", "README.md"):
            continue
        if path in OWNERS:
            checks.update(OWNERS[path])
            continue
        if path.startswith(("crates/", "src/", "resources/", "scripts/", "examples/", "tests/", "fuzz/", "LICENSE")):
            checks.add("source")
        if path.startswith(("src/graphics/", "crates/vendor/glyphon/", "examples/gpu_portability/")) or path == "src/graphics.rs":
            checks.add("gpu")
        elif path.startswith(("src/", "resources/")):
            checks.update(CONTRACTS)
            if not path.startswith(("src/automation/", "src/document/", "src/transport/pty/", "resources/")):
                checks.add("gpu")
        elif path.startswith("tests/"):
            checks.add("core")
        elif path.startswith("crates/operations/"):
            checks.add("operations")
        elif path.startswith("crates/remote/"):
            checks.update(("remote", "bindings"))
        elif path.startswith(("crates/c/", "crates/bindings/")):
            checks.add("clients")
            if path.startswith("crates/bindings/src/") or path == "crates/bindings/Cargo.toml":
                checks.add("bindings")
        elif path.startswith(("crates/wasm/", "scripts/package-browser")):
            checks.add("browser")
        elif path.startswith(("scripts/native", "scripts/check-native-", "scripts/report-native-",
                              "scripts/replay-native-", "scripts/sdk-", "LICENSE")):
            checks.add("clients")
        elif path in ("scripts/check-gpu-portability.sh", ".github/workflows/gpu-portability.yml"):
            checks.update(("source", "gpu"))
        elif path in (".github/workflows/behavior.yml", "scripts/check-behavior.sh"):
            checks.update(CONTRACTS)
        elif path == ".github/workflows/native-sdk.yml":
            checks.add("clients")
        elif path == ".github/workflows/browser-artifacts.yml":
            checks.add("browser")
        elif not path.startswith(("examples/", "fuzz/", "crates/node/", "scripts/")) or path in (
            "scripts/ci.py", "scripts/ci_evidence.py", "scripts/test-ci.py", "scripts/ci-vt.py", "scripts/install-vt.sh"
        ):
            # Shared manifests, VT, build configuration and unknown inputs: don't guess.
            return ROUTINE
    return checks


def outdated(paths):
    """Checks whose earlier result these changes outdate.

    Selection skips some checks although their job compiles the changed path, such as the SDKs for src/.
    Reuse is stricter, so an old result never stands in for a job that would compile newer sources.
    """
    checks = set(affected(paths))
    for path in paths:
        if path.startswith(("src/", "resources/", "crates/vendor/")):
            return REUSABLE
        if path.startswith("crates/remote/"):
            checks.add("operations")
        # An unknown path outdates the SDK result.
        if not path.startswith(SDK_UNRELATED) and not OWNERS.get(path, {"clients"}) <= {"release", "source"}:
            checks.add("clients")
    return checks


def vt_consumers(checks):
    # Every selected contract group runs in one job.
    return bool(checks & CONTRACTS) + ("clients" in checks) + ("gpu" in checks)


def vt_mode(checks):
    if "seed-vt" in checks:
        return "seed"
    return "share" if vt_consumers(checks) > 1 else ""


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
    results = {check: run.jobs[name]["conclusion"] for check, name in REUSABLE_JOBS.items() if name in run.jobs}
    contracts = run.jobs.get(CONTRACT_JOB)
    if contracts:
        # One job runs only the groups that its plan selected. Its step records them.
        for step in contracts["steps"]:
            if step["name"].startswith(CONTRACT_STEP):
                groups = step["name"].removeprefix(CONTRACT_STEP).split(",")
                results.update(dict.fromkeys(CONTRACTS.intersection(groups), contracts["conclusion"]))
    return {check: result for check, result in results.items() if result not in ("skipped", "cancelled")}


def used_main_inputs(run, check):
    """Whether the job shows that it used no cache that only the PR wrote. A missing step shows nothing."""
    if check == "source":
        return True  # This job restores only caches that main saved.
    markers = {PR_VT_STEP, PR_SDK_STEP} if check == "clients" else {PR_VT_STEP}
    jobs = [(run.jobs[REUSABLE_JOBS.get(check, CONTRACT_JOB)], markers)]
    producer = run.jobs.get(VT_JOB)
    if producer and producer["conclusion"] != "skipped":
        jobs.append((producer, {PR_VT_STEP}))
    return all(required <= {step["name"] for step in job["steps"] if step["conclusion"] == "skipped"}
               for job, required in jobs)


def reusable(checks, repo, number, branch, current_run=None, merged=False):
    """Map checks to the PR run that already passed them on content equivalent to this checkout.

    Compare this checkout directly with the merge that executed the job, never through a run that skipped it.
    The rest of that run can have failed. A change to CI itself selects every check, so it reuses nothing.
    A merge also refuses results that depend on a cache only the PR wrote.
    """
    pending = checks & REUSABLE
    proven = {}
    try:
        for run in pr_runs(repo, number, branch) if pending else ():
            if run.id == current_run:
                continue
            results = {check: result for check, result in executed(run).items() if check in pending}
            if not results:
                continue
            for check in results.keys() - outdated(run.changed):
                # The newest result on equivalent content decides. Don't search past a failure.
                pending.remove(check)
                if results[check] != "success" or merged and not used_main_inputs(run, check):
                    continue
                # Independent consumers use the client baseline, so it must remain available.
                if check == "clients" and not run.artifact(f"native-sdk-baseline-linux-x86_64-glibc-{run.commit}"):
                    continue
                proven[check] = run
            if not pending:
                break
    except LOOKUP_ERRORS as error:
        print(f"Cannot establish earlier PR results ({error}); running the remaining checks.")
    return proven


def plan(event, payload, repo):
    if event == "workflow_dispatch":
        # A dispatch without inputs uses the declared default, full.
        mode = payload.get("inputs", {}).get("mode") or "full"
        if mode in ("prebuild-vt", "platform"):
            if payload["ref"] not in ("main", "refs/heads/main") or payload["repository"]["fork"]:
                raise ValueError(f"Mode {mode} requires the upstream main branch")
            if mode == "platform":
                # privacy and release add only plan-job tests, never a build.
                return {"platforms", "privacy", "release"}, "Platform-only companion to a local release"
            return {"seed-vt"}, "Prepare only the Linux CI dependency"
        if mode == "linux":
            return ROUTINE, "Manual validation"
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
    remaining = (checks & REUSABLE) - reusable(checks, repo, number, branch, merged=True).keys()
    reason = f"Identical merge tree and parents: [successful PR validation]({url})"
    if remaining:
        reason += "\n\nRepeating the checks that no executed PR job with trusted inputs proves."
    # Check for an evicted VT cache after a relevant merge. Never build for docs alone.
    if vt_consumers(checks) and not vt_consumers(remaining):
        remaining.add("seed-vt")
    return remaining, reason


def main():
    env = os.environ
    event, repo = env["GITHUB_EVENT_NAME"], env["GITHUB_REPOSITORY"]
    payload = json.loads(Path(env["GITHUB_EVENT_PATH"]).read_text())
    checks, reason = plan(event, payload, repo)
    proven = {}
    # "Re-run all jobs" is an explicit request for fresh results. Forks have no token and reuse nothing.
    if (event == "pull_request" and env["GITHUB_RUN_ATTEMPT"] == "1"
            and (payload["pull_request"]["head"]["repo"] or {}).get("full_name") == repo):
        proven = reusable(checks, repo, payload["number"], payload["pull_request"]["head"]["ref"],
                          current_run=int(env["GITHUB_RUN_ID"]))
        checks = checks - proven.keys()
    with open(env["GITHUB_OUTPUT"], "a") as output:
        print("groups=" + ",".join(sorted(checks & CONTRACTS)), file=output)
        print(f"vt={vt_mode(checks)}", file=output)
        for name in sorted(ROUTINE - CONTRACTS | {"platforms"}):
            print(f"{name}={str(name in checks).lower()}", file=output)
    with open(env["GITHUB_STEP_SUMMARY"], "a") as summary:
        print(reason, file=summary)
        for check, run in sorted(proven.items()):
            print(f"\nReused {check}: passed in [run {run.id}, attempt {run.attempt}]({run.url}); "
                  "no later change affects it.", file=summary)
        if checks:
            print("\nSelected: " + ", ".join(sorted(checks)), file=summary)
        else:
            print("\nNo compilation needed.", file=summary)


if __name__ == "__main__":
    main()
