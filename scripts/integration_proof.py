"""Read-only proof that protected main received an already checked integrated tree.

Nothing here promotes receipts or artifacts. Missing metadata keeps ordinary CI.
The fixed run title is GitHub's github.sha context, not a PR title or supplied SHA.
Its workflow and all CI scripts must have the same Git objects as trusted main.
"""

from datetime import datetime
import json
import os
import re
import subprocess
import time

REPOSITORY = "reyamira/terminal-engine"
WORKFLOW = ".github/workflows/ci.yml"
CONTEXT = "CI integration"
ACTIONS_APP = 15368
SHA = re.compile(r"[0-9a-f]{40}")
MARKER = re.compile(r"integration/(pull_request|merge_group)/([0-9a-f]{40})")
POLICY_ROOTS = (".github", "scripts", ".actionlint.yml", ".actionlint.yaml")


def require(condition):
    if not condition:
        raise ValueError("No exact integrated-tree proof")


def object_sha(value):
    require(isinstance(value, str) and SHA.fullmatch(value) and value != "0" * 40)
    return value


def timestamp(value):
    result = datetime.fromisoformat(value.replace("Z", "+00:00"))
    require(result.tzinfo is not None)
    return result


def strict_rules(values):
    """Require the effective main rules, without privileged bypass inspection.

    A bypass cannot replace actual CI evidence: every accepted result still
    needs a successful official-app run for this exact base and tree.
    """
    require(isinstance(values, list) and len(values) < 100)
    required = {"deletion", "non_fast_forward", "pull_request"}
    if not required <= {rule["type"] for rule in values}:
        return False
    return any(
        rule["type"] == "required_status_checks"
        and rule["parameters"].get("strict_required_status_checks_policy") is True
        and rule["parameters"].get("do_not_enforce_on_create") is False
        and any(check.get("context") == CONTEXT and check.get("integration_id") == ACTIONS_APP
                for check in rule["parameters"].get("required_status_checks", []))
        for rule in values)


class GitHub:
    """Bounded GET-only access. No checkout, refs, settings, or remote state change."""

    def __init__(self):
        self.deadline = time.monotonic() + 25

    def __call__(self, path):
        remaining = self.deadline - time.monotonic()
        require(remaining > 0)
        result = subprocess.run(
            ["gh", "api", "--hostname", "github.com", "--method", "GET",
             "-H", "Accept: application/vnd.github+json", "-H", "X-GitHub-Api-Version: 2022-11-28",
             f"repos/{REPOSITORY}/{path}"], check=True, capture_output=True,
            timeout=min(5, remaining))
        require(len(result.stdout) <= 4 * 1024 * 1024)
        return json.loads(result.stdout)


class Proof:
    def __init__(self, api):
        self.api = api
        self.commits = {}
        self.policies = {}

    def commit(self, sha):
        sha = object_sha(sha)
        if sha not in self.commits:
            value = self.api(f"git/commits/{sha}")
            require(value["sha"] == sha)
            object_sha(value["tree"]["sha"])
            self.commits[sha] = value
        return self.commits[sha]

    def policy(self, sha):
        tree = self.commit(sha)["tree"]["sha"]
        if tree not in self.policies:
            value = self.api(f"git/trees/{tree}")
            require(value["sha"] == tree and value.get("truncated") is False)
            entries = {entry["path"]: (entry["mode"], entry["type"], entry["sha"])
                       for entry in value["tree"] if entry["path"] in POLICY_ROOTS}
            require(all(name in entries and entries[name][1] == "tree" for name in (".github", "scripts")))
            self.policies[tree] = entries
        return self.policies[tree]

    def main(self, after):
        branch = self.api("branches/main")
        require(branch["name"] == "main" and branch["protected"] is True
                and branch["commit"]["sha"] == after)
        rules = self.api("rules/branches/main?per_page=100")
        require(strict_rules(rules))
        return rules

    def merged_prs(self, after):
        values = self.api(f"commits/{after}/pulls?per_page=100")
        require(isinstance(values, list) and len(values) < 100)
        result = []
        for value in values:
            number = value["number"]
            require(type(number) is int and number > 0)
            pr = self.api(f"pulls/{number}")
            if (pr.get("merged") is True and pr.get("state") == "closed"
                    and pr.get("merge_commit_sha") == after and pr.get("merged_at")
                    and pr["base"]["ref"] == "main"
                    and pr["base"]["repo"]["full_name"] == REPOSITORY
                    and pr["base"]["repo"].get("fork") is False):
                object_sha(pr["head"]["sha"])
                result.append(pr)
        return result

    def ancestry(self, before, after, pr):
        parents = [parent["sha"] for parent in self.commit(after)["parents"]]
        # Merge and squash have a direct before parent. Rebase can produce several
        # commits: accept only the complete linear range GitHub binds to this PR.
        if parents in ([before], [before, pr["head"]["sha"]]):
            return True
        comparison = self.api(f"compare/{before}...{after}?per_page=100")
        if (comparison.get("status") != "ahead" or comparison["base_commit"]["sha"] != before
                or comparison["merge_base_commit"]["sha"] != before
                or comparison.get("total_commits") != pr.get("commits")
                or not 0 < comparison.get("total_commits", 0) < 100
                or len(comparison["commits"]) != comparison["total_commits"]):
            return False
        parent = before
        for commit in comparison["commits"]:
            if [item["sha"] for item in commit["parents"]] != [parent]:
                return False
            parent = commit["sha"]
        return parent == after

    def run(self, run, before, after, pr, policy):
        if not (run.get("path") == WORKFLOW
                and run.get("status") == "completed" and run.get("conclusion") == "success"
                and run["repository"]["full_name"] == REPOSITORY
                and run["repository"].get("fork") is False):
            return False
        marker = MARKER.fullmatch(run.get("display_title", ""))
        if not marker or marker[1] != run.get("event"):
            return False
        tested = marker[2]
        commit = self.commit(tested)
        parents = [parent["sha"] for parent in commit["parents"]]
        if not (len(parents) == 2 and parents[0] == before
                and commit["tree"]["sha"] == self.commit(after)["tree"]["sha"]
                and self.policy(tested) == policy and self.policy(run["head_sha"]) == policy
                and timestamp(run["updated_at"]) <= timestamp(pr["merged_at"])):
            return False
        if run["event"] == "pull_request":
            pull_requests = run["pull_requests"]
            require(isinstance(pull_requests, list))
            # GitHub can clear this association after merge. The exact merged
            # head still binds the run; nonempty metadata must match in full.
            associated = (any(item["number"] == pr["number"] and item["head"]["sha"] == pr["head"]["sha"]
                              and item["base"]["sha"] == before for item in pull_requests)
                          if pull_requests else run["head_sha"] == pr["head"]["sha"])
            if not (parents[1] == pr["head"]["sha"] and run["head_sha"] in (tested, pr["head"]["sha"])
                    and associated):
                return False
        elif not (run["head_sha"] == tested and run["head_branch"].startswith("gh-readonly-queue/main/")
                  and run["head_repository"]["full_name"] == REPOSITORY):
            return False
        suite_id = run["check_suite_id"]
        require(type(suite_id) is int and suite_id > 0)
        suite = self.api(f"check-suites/{suite_id}")
        if not (suite["head_sha"] == run["head_sha"] and suite["app"]["id"] == ACTIONS_APP
                and suite["app"]["slug"] == "github-actions"):
            return False
        checks = self.api(f"check-suites/{suite_id}/check-runs?per_page=100")
        require(checks["total_count"] == len(checks["check_runs"]) < 100)
        integration = [check for check in checks["check_runs"] if check["name"] == CONTEXT]
        return (len(integration) == 1 and integration[0]["app"]["id"] == ACTIONS_APP
                and integration[0]["check_suite"]["id"] == suite_id
                and integration[0]["status"] == "completed" and integration[0]["conclusion"] == "success")

    def verify(self, before, after):
        object_sha(before)
        object_sha(after)
        require(before != after)
        protection = self.main(after)
        policy = self.policy(before)
        require(self.policy(after) == policy)
        prs = [pr for pr in self.merged_prs(after) if self.ancestry(before, after, pr)]
        require(prs)
        # Lists are bounded, not a historical search. Missing or old coverage is
        # ordinary CI, not a reason to fetch more data or trust cached evidence.
        for event in ("pull_request", "merge_group"):
            runs = self.api(f"actions/workflows/ci.yml/runs?event={event}&status=success&per_page=30")
            for summary in runs["workflow_runs"]:
                run_id = summary["id"]
                require(type(run_id) is int and run_id > 0)
                # Ignore unrelated recent runs; this only filters candidates.
                # run() independently validates exact parents, policy, and associations.
                marker = MARKER.fullmatch(summary.get("display_title", ""))
                if not marker or marker[1] != event:
                    continue
                if event == "pull_request" and not any(
                        any(item.get("number") == pr["number"] for item in summary.get("pull_requests", []))
                        if summary.get("pull_requests") else summary.get("head_sha") == pr["head"]["sha"]
                        for pr in prs):
                    continue
                if any(self.run(summary, before, after, pr, policy) for pr in prs):
                    require(self.main(after) == protection)
                    return True
        return False


def verified_integration(before, after):
    """Return False unless live GitHub metadata proves this trusted main push."""
    if not (os.environ.get("GITHUB_EVENT_NAME") == "push"
            and os.environ.get("GITHUB_REPOSITORY") == REPOSITORY
            and os.environ.get("GITHUB_REF") == "refs/heads/main"
            and os.environ.get("GITHUB_SHA") == after):
        return False
    try:
        return Proof(GitHub()).verify(before, after)
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError, AttributeError):
        return False
