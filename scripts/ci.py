"""Select Linux checks for a PR or push. Manual validation never reuses a PR."""

import json
import os
from pathlib import Path
import re
import subprocess


CONTRACTS = {"core", "remote", "bindings", "operations"}
ROUTINE = CONTRACTS | {"source", "gpu", "clients", "browser", "privacy", "release"}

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
    # The hosted source job and the local release run the same consumer check.
    "scripts/check-source-consumer.sh": {"source"},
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
                              "scripts/replay-native-", "LICENSE")) or path == "scripts/sdk-runner-metrics.py":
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
            "scripts/ci.py", "scripts/test-ci.py", "scripts/ci-vt.py", "scripts/install-vt.sh"
        ):
            # Shared manifests, VT, build configuration and unknown inputs: don't guess.
            return ROUTINE
    return checks


def vt_consumers(checks):
    # Every selected contract group runs in one job.
    return bool(checks & CONTRACTS) + ("clients" in checks) + ("gpu" in checks)


def vt_mode(checks):
    if "seed-vt" in checks:
        return "seed"
    return "share" if vt_consumers(checks) > 1 else ""


def api(path):
    result = subprocess.check_output(["gh", "api", path], timeout=10)
    return json.loads(result)


def verified_merge(repo, before, parents, tree):
    """Accept only a successful same-repo PR run on this precise merge result."""
    if len(parents) != 2 or parents[0] != before:
        return None
    head = parents[1]
    try:
        runs = api(f"repos/{repo}/actions/workflows/ci.yml/runs?event=pull_request&head_sha={head}&per_page=10")
        for run in runs["workflow_runs"]:
            if (run["event"] != "pull_request" or run["head_sha"] != head
                    or not run["head_repository"] or run["head_repository"]["full_name"] != repo
                    or run["path"] != ".github/workflows/ci.yml"):
                continue
            # Don't search past a newer failure or pending run for the same head.
            if run["status"] != "completed" or run["conclusion"] != "success":
                return None
            match = re.fullmatch(r"PR #\d+ / ([0-9a-f]{40})", run["display_title"])
            if not match:
                return None
            # Actions reports the PR branch head, not the synthetic commit it tested.
            # Resolve that commit on GitHub; never download code or artifacts from a PR.
            tested = api(f"repos/{repo}/git/commits/{match[1]}")
            if tested["tree"]["sha"] == tree and [p["sha"] for p in tested["parents"]] == parents:
                return run["html_url"]
            return None
    except (subprocess.SubprocessError, OSError, ValueError, KeyError, TypeError) as error:
        print(f"Cannot establish PR coverage ({error}); running push checks.")
    return None


def git(*args):
    return subprocess.check_output(["git", *args])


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
    if proof:
        # Check for an evicted VT cache after a relevant merge. Never build for docs alone.
        checks = {"seed-vt"} if vt_consumers(affected(paths)) else set()
        return checks, f"Identical merge tree and parents: [successful PR validation]({proof})"
    return affected(paths), f"{len(paths)} changed paths"


def main():
    env = os.environ
    checks, reason = plan(env["GITHUB_EVENT_NAME"], json.loads(Path(env["GITHUB_EVENT_PATH"]).read_text()),
                          env["GITHUB_REPOSITORY"])
    with open(env["GITHUB_OUTPUT"], "a") as output:
        print("groups=" + ",".join(sorted(checks & CONTRACTS)), file=output)
        print(f"vt={vt_mode(checks)}", file=output)
        for name in sorted(ROUTINE - CONTRACTS | {"platforms"}):
            print(f"{name}={str(name in checks).lower()}", file=output)
    with open(env["GITHUB_STEP_SUMMARY"], "a") as summary:
        print(reason, file=summary)
        if checks:
            print("\nSelected: " + ", ".join(sorted(checks)), file=summary)
        else:
            print("\nNo compilation needed.", file=summary)


if __name__ == "__main__":
    main()
