"""Find earlier CI runs of one same-repository PR and exactly what each of them tested.

Run as a script in the SDK job, it reports the newest resumable SDK artifact of the PR.
Callers treat every error as missing evidence and do the real work.
"""

from dataclasses import dataclass, replace
from functools import cached_property
import json
import os
from pathlib import Path
import re
import subprocess
import time
from urllib.parse import quote

from products import CHECKS


WORKFLOW = ".github/workflows/ci.yml"
SDK_UPLOAD_STEP = "Preserve resumable SDK evidence"
# These produce or select the SDK artifact. A change to one of them refuses it.
SDK_PRODUCERS = {"scripts/ci_evidence.py", "scripts/products.py", "scripts/check-native-sdks.sh",
                 "scripts/native-client-cache.sh", "scripts/native_client_cache.py", "scripts/sdk-pr-artifacts.py"}
LOOKUP_ERRORS = (subprocess.SubprocessError, OSError, ValueError, KeyError, TypeError)
# The plan job has three minutes. A slow API must cost reuse, not the job.
LOOKUP_SECONDS = 45


def api(path):
    result = subprocess.check_output(["gh", "api", path], timeout=10)
    return json.loads(result)


def git(*args):
    return subprocess.check_output(["git", *args])


def current_files():
    """Map each path of the checked-out commit to its mode and object."""
    files = {}
    for entry in os.fsdecode(git("ls-tree", "-r", "-z", "HEAD")).split("\0")[:-1]:
        metadata, path = entry.split("\t", 1)
        mode, _, sha = metadata.split(" ")
        files[path] = mode, sha
    return files


@dataclass
class PRRun:
    repo: str
    id: int
    attempt: int
    head: str
    commit: str  # The synthetic merge that checkout tested, not the PR head.
    url: str

    @cached_property
    def jobs(self):
        """The jobs of this exact attempt by name, including results that a partial rerun kept."""
        page = api(f"repos/{self.repo}/actions/runs/{self.id}/attempts/{self.attempt}/jobs?per_page=100")
        jobs = {job["name"]: job for job in page["jobs"]}
        if len(jobs) != page["total_count"]:
            raise ValueError(f"Incomplete or ambiguous job list for run {self.id}")
        for job in jobs.values():
            if (job["run_id"], job["run_attempt"], job["head_sha"]) != (self.id, self.attempt, self.head):
                raise ValueError(f"Job {job['id']} belongs to another run, attempt or commit")
        return jobs

    @cached_property
    def changed(self):
        """Paths that differ between the tested merge and this checkout, including base changes."""
        commit = api(f"repos/{self.repo}/git/commits/{self.commit}")
        if len(commit["parents"]) != 2 or commit["parents"][1]["sha"] != self.head:
            raise ValueError(f"Run {self.id} did not test a merge of its PR head")
        tree = api(f"repos/{self.repo}/git/trees/{commit['tree']['sha']}?recursive=1")
        if tree["truncated"]:
            raise ValueError(f"Incomplete tree for run {self.id}")
        tested = {entry["path"]: (entry["mode"], entry["sha"])
                  for entry in tree["tree"] if entry["type"] != "tree"}
        return {path for path, _ in tested.items() ^ current_files().items()}

    def artifact(self, name):
        """The only unexpired artifact with this name in this run, or None."""
        found = api(f"repos/{self.repo}/actions/runs/{self.id}/artifacts?name={name}")["artifacts"]
        if len(found) != 1:
            return None
        artifact, = found
        source = artifact["workflow_run"]
        valid = (artifact["name"] == name and not artifact["expired"]
                 and (source["id"], source["head_sha"]) == (self.id, self.head)
                 and re.fullmatch(r"sha256:[0-9a-f]{64}", artifact["digest"] or ""))
        return artifact if valid else None


def pr_runs(repo, number, branch):
    """Yield the runs of this PR at their latest attempt, newest first. Runs from forks never match."""
    deadline = time.monotonic() + LOOKUP_SECONDS
    runs = api(f"repos/{repo}/actions/workflows/ci.yml/runs"
               f"?event=pull_request&branch={quote(branch, safe='')}&per_page=10")
    for run in runs["workflow_runs"]:
        if time.monotonic() > deadline:
            raise TimeoutError(f"Earlier runs took longer than {LOOKUP_SECONDS}s to read")
        if (run["event"] != "pull_request" or run["path"] != WORKFLOW or run["head_branch"] != branch
                or not run["head_repository"] or run["head_repository"]["full_name"] != repo):
            continue
        title = re.fullmatch(rf"PR #{number} / ([0-9a-f]{{40}})", run["display_title"])
        # The PR controls the title. GitHub records the merge that supplied the called workflows.
        called = {(workflow["sha"], workflow["ref"]) for workflow in run["referenced_workflows"]}
        if title and called == {(title[1], f"refs/pull/{number}/merge")}:
            yield PRRun(repo, run["id"], run["run_attempt"], run["head_sha"], title[1], run["html_url"])


def sdk_artifact(repo, number, branch, run_id, attempt):
    """Return the newest SDK artifact of this PR from an earlier run or an earlier attempt of this run.

    The SDK gate can fail after its upload step succeeds, so the step must succeed, not the job.
    """
    for run in pr_runs(repo, number, branch):
        latest = attempt - 1 if run.id == run_id else run.attempt
        for earlier in range(latest, 0, -1):
            source = replace(run, attempt=earlier)
            steps = source.jobs.get(CHECKS["clients"].job, {}).get("steps", ())
            if not any(step["name"] == SDK_UPLOAD_STEP and step["conclusion"] == "success" for step in steps):
                continue
            # A partial rerun keeps the job of an older attempt. Its artifact keeps the older name.
            artifact = source.artifact(f"sdk-pr-resume-{run.id}-{earlier}")
            if not artifact:
                continue
            if any(path in SDK_PRODUCERS or path.startswith(".github/") for path in source.changed):
                break
            return {"run_id": run.id, "artifact_id": artifact["id"], "digest": artifact["digest"]}
    return {}


def main():
    env = os.environ
    if env["GITHUB_EVENT_NAME"] != "pull_request":
        raise SystemExit("Only a pull request can resume SDK evidence")
    pull_request = json.loads(Path(env["GITHUB_EVENT_PATH"]).read_text())["pull_request"]
    try:
        found = sdk_artifact(env["GITHUB_REPOSITORY"], pull_request["number"], pull_request["head"]["ref"],
                             int(env["GITHUB_RUN_ID"]), int(env["GITHUB_RUN_ATTEMPT"]))
    except LOOKUP_ERRORS as error:
        print(f"Cannot establish SDK evidence ({error}); building every client.")
        return
    print(f"Resumable SDK evidence: {found or 'none'}")
    with open(env["GITHUB_OUTPUT"], "a") as output:
        for name, value in found.items():
            print(f"{name}={value}", file=output)


if __name__ == "__main__":
    main()
