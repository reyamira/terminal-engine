"""Read the job results that GitHub recorded for one same-repository PR, and exactly what each run tested.

A merge to `main` uses this evidence. It never downloads code, caches or artifacts of the PR.
Callers treat every error as missing evidence and do the real work.
"""

from dataclasses import dataclass
from functools import cached_property
import json
import os
import re
import subprocess
import time
from urllib.parse import quote


WORKFLOW = ".github/workflows/ci.yml"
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
