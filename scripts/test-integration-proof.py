"""Offline semantic checks for the protected-main exact-tree trust boundary."""

import copy
import subprocess
import unittest
from unittest.mock import Mock, patch

import integration_proof as proof


def sha(number):
    return f"{number:040x}"


BEFORE, AFTER, TESTED, HEAD = (sha(number) for number in range(1, 5))
OLD_TREE, RESULT_TREE, HEAD_TREE = (sha(number) for number in range(5, 8))
WORKFLOW_ID, RUN_ID, SUITE_ID = 11, 12, 13
ENV = {"GITHUB_EVENT_NAME": "push", "GITHUB_REPOSITORY": proof.REPOSITORY,
       "GITHUB_REF": "refs/heads/main", "GITHUB_SHA": AFTER}


class Metadata:
    """Authoritative API-shaped inputs to the pure verifier; no network or PRs."""

    def __init__(self):
        self.calls = []
        self.values = {}
        self.rules = [
            {"type": name} for name in ("deletion", "non_fast_forward", "pull_request")
        ] + [{"type": "required_status_checks", "parameters": {
            "strict_required_status_checks_policy": True, "do_not_enforce_on_create": False,
            "required_status_checks": [{"context": proof.CONTEXT, "integration_id": proof.ACTIONS_APP}]}}]
        self.values["branches/main"] = {"name": "main", "protected": True, "commit": {"sha": AFTER}}
        self.values["rules/branches/main?per_page=100"] = self.rules
        for commit, tree, parents in ((BEFORE, OLD_TREE, []), (AFTER, RESULT_TREE, [BEFORE]),
                                      (TESTED, RESULT_TREE, [BEFORE, HEAD]), (HEAD, HEAD_TREE, [BEFORE])):
            self.values[f"git/commits/{commit}"] = {
                "sha": commit, "tree": {"sha": tree}, "parents": [{"sha": parent} for parent in parents]}
            self.values[f"git/trees/{tree}"] = {
                "sha": tree, "truncated": False, "tree": [
                    {"path": name, "mode": "040000", "type": "tree", "sha": sha(number)}
                    for name, number in (("scripts", 20), (".github", 21))]}
        self.values[f"commits/{AFTER}/pulls?per_page=100"] = [{"number": 1}]
        self.pr = {"number": 1, "merged": True, "state": "closed", "merge_commit_sha": AFTER,
                   "merged_at": "2026-12-24T01:00:00Z", "commits": 2,
                   "base": {"ref": "main", "sha": BEFORE,
                            "repo": {"full_name": proof.REPOSITORY, "fork": False}},
                   "head": {"sha": HEAD}}
        self.values["pulls/1"] = self.pr
        self.run = {"id": RUN_ID, "workflow_id": WORKFLOW_ID, "path": proof.WORKFLOW,
                    "status": "completed", "conclusion": "success", "event": "pull_request",
                    "display_title": f"integration/pull_request/{TESTED}",
                    "repository": {"full_name": proof.REPOSITORY, "fork": False},
                    "head_sha": HEAD, "head_branch": "feature", "head_repository": {"full_name": proof.REPOSITORY},
                    "updated_at": "2026-12-24T00:59:00Z", "check_suite_id": SUITE_ID,
                    "pull_requests": [{"number": 1, "head": {"sha": HEAD}, "base": {"sha": BEFORE}}]}
        self.values["actions/workflows/ci.yml/runs?event=pull_request&status=success&per_page=30"] = {
            "workflow_runs": [self.run]}
        self.values["actions/workflows/ci.yml/runs?event=merge_group&status=success&per_page=30"] = {
            "workflow_runs": []}
        self.values[f"check-suites/{SUITE_ID}"] = {
            "head_sha": HEAD, "app": {"id": proof.ACTIONS_APP, "slug": "github-actions"}}
        self.check = {"name": proof.CONTEXT, "status": "completed", "conclusion": "success",
                      "app": {"id": proof.ACTIONS_APP}, "check_suite": {"id": SUITE_ID}}
        self.values[f"check-suites/{SUITE_ID}/check-runs?per_page=100"] = {
            "total_count": 1, "check_runs": [self.check]}

    def __call__(self, path):
        self.calls.append(path)
        return copy.deepcopy(self.values[path])

    def verify(self):
        with patch.dict(proof.os.environ, ENV, clear=True), patch.object(proof, "GitHub", return_value=self):
            return proof.verified_integration(BEFORE, AFTER)


class ExactIntegration(unittest.TestCase):
    def test_squash_and_merge_use_result_tree_not_commit_identity(self):
        for parents in ([BEFORE], [BEFORE, HEAD]):
            metadata = Metadata()
            metadata.values[f"git/commits/{AFTER}"]["parents"] = [{"sha": parent} for parent in parents]
            self.assertTrue(metadata.verify())
            self.assertEqual(metadata.calls.count("branches/main"), 2)
            self.assertFalse(any(path.startswith(("rulesets", "contents/", "actions/runs/"))
                                 for path in metadata.calls))

    def test_merged_run_with_empty_association_needs_exact_pr_head(self):
        metadata = Metadata()
        metadata.run["pull_requests"] = []
        self.assertTrue(metadata.verify())
        for head in (TESTED, sha(100)):
            metadata.run["head_sha"] = head
            metadata.values[f"check-suites/{SUITE_ID}"]["head_sha"] = head
            self.assertFalse(metadata.verify())

    def test_nonempty_association_cannot_use_head_fallback(self):
        for field, value in (("number", 2), ("head", {"sha": sha(100)}),
                             ("base", {"sha": sha(100)})):
            metadata = Metadata()
            metadata.run["pull_requests"][0][field] = value
            self.assertFalse(metadata.verify())
        for association in (None, {}, ""):
            metadata = Metadata()
            metadata.run["pull_requests"] = association
            self.assertFalse(metadata.verify())

    def test_rebase_needs_complete_linear_range_and_exact_tree(self):
        metadata = Metadata()
        intermediate = sha(90)
        metadata.values[f"git/commits/{AFTER}"]["parents"] = [{"sha": intermediate}]
        comparison = {"status": "ahead", "base_commit": {"sha": BEFORE},
                      "merge_base_commit": {"sha": BEFORE}, "total_commits": 2,
                      "commits": [{"sha": intermediate, "parents": [{"sha": BEFORE}]},
                                  {"sha": AFTER, "parents": [{"sha": intermediate}]}]}
        metadata.values[f"compare/{BEFORE}...{AFTER}?per_page=100"] = comparison
        self.assertTrue(metadata.verify())
        comparison["commits"][0]["parents"] = [{"sha": sha(91)}]
        self.assertFalse(metadata.verify())

    def test_merge_queue_needs_platform_marker_and_queue_ref(self):
        metadata = Metadata()
        metadata.run.update(event="merge_group", head_sha=TESTED, head_branch="gh-readonly-queue/main/pr-1",
                            display_title=f"integration/merge_group/{TESTED}")
        metadata.values[f"check-suites/{SUITE_ID}"]["head_sha"] = TESTED
        metadata.values["actions/workflows/ci.yml/runs?event=pull_request&status=success&per_page=30"]["workflow_runs"] = []
        metadata.values["actions/workflows/ci.yml/runs?event=merge_group&status=success&per_page=30"]["workflow_runs"] = [metadata.run]
        self.assertTrue(metadata.verify())
        metadata.run["head_branch"] = "feature"
        self.assertFalse(metadata.verify())

    def test_no_direct_push_or_stale_merge_association(self):
        for replacement in ([], [{"number": 1}]):
            metadata = Metadata()
            metadata.values[f"commits/{AFTER}/pulls?per_page=100"] = replacement
            metadata.pr["merge_commit_sha"] = sha(100)
            self.assertFalse(metadata.verify())

    def test_different_base_or_result_cannot_reuse_success(self):
        for commit, field, replacement in ((TESTED, "parents", [{"sha": sha(100)}, {"sha": HEAD}]),
                                           (TESTED, "tree", {"sha": OLD_TREE})):
            metadata = Metadata()
            metadata.values[f"git/commits/{commit}"][field] = replacement
            self.assertFalse(metadata.verify())

    def test_policy_changes_on_head_or_integrated_tree_are_not_trusted(self):
        for tree in (RESULT_TREE, HEAD_TREE):
            metadata = Metadata()
            metadata.values[f"git/trees/{tree}"]["tree"][0]["sha"] = sha(100)
            self.assertFalse(metadata.verify())

    def test_success_needs_trusted_workflow_marker_and_metadata(self):
        for field, value in (("event", "push"), ("conclusion", "failure"), ("status", "in_progress"),
                             ("path", ".github/workflows/other.yml"),
                             ("display_title", f"PR #1 / {TESTED}"),
                             ("updated_at", "2026-12-24T01:01:00Z")):
            metadata = Metadata()
            metadata.run[field] = value
            self.assertFalse(metadata.verify(), (field, value))
        metadata = Metadata()
        metadata.run["repository"]["fork"] = True
        self.assertFalse(metadata.verify())

    def test_gate_is_exact_successful_official_app_check(self):
        for field, value in (("conclusion", "skipped"), ("name", "similar integration"),
                             ("app", {"id": 123}), ("check_suite", {"id": 123})):
            metadata = Metadata()
            metadata.check[field] = value
            self.assertFalse(metadata.verify())
        metadata = Metadata()
        metadata.values[f"check-suites/{SUITE_ID}/check-runs?per_page=100"]["total_count"] = 101
        self.assertFalse(metadata.verify())

    def test_effective_rules_must_require_strict_app_bound_ci_and_pr(self):
        # Effective rules expose no privileged bypass_actors field. Its absence
        # cannot disable the proof, or replace successful exact-tree evidence.
        self.assertTrue(Metadata().verify())
        for missing in ("pull_request", "deletion", "non_fast_forward", "required_status_checks"):
            metadata = Metadata()
            metadata.rules[:] = [rule for rule in metadata.rules if rule["type"] != missing]
            self.assertFalse(metadata.verify())
        for field, value in (("strict_required_status_checks_policy", False), ("do_not_enforce_on_create", True),
                             ("required_status_checks", [{"context": proof.CONTEXT, "integration_id": None}])):
            metadata = Metadata()
            metadata.rules[-1]["parameters"][field] = value
            self.assertFalse(metadata.verify())

    def test_main_and_protection_rechecked_before_success(self):
        for endpoint in ("branches/main", "rules/branches/main?per_page=100"):
            metadata = Metadata()
            original = metadata.__call__
            count = 0

            def changed(path):
                nonlocal count
                if path == endpoint:
                    count += 1
                    if count == 2:
                        if path == "branches/main":
                            metadata.values[path]["commit"]["sha"] = sha(100)
                        else:
                            metadata.rules[-1]["parameters"]["strict_required_status_checks_policy"] = False
                return original(path)

            with patch.dict(proof.os.environ, ENV, clear=True), patch.object(proof, "GitHub", return_value=changed):
                self.assertFalse(proof.verified_integration(BEFORE, AFTER))

    def test_permission_failure_and_bad_metadata_fail_closed(self):
        for failure in (subprocess.CalledProcessError(1, "gh"), subprocess.TimeoutExpired("gh", 1),
                        FileNotFoundError("gh"), KeyError("missing"), ValueError("invalid JSON")):
            with patch.dict(proof.os.environ, ENV, clear=True), patch.object(proof, "GitHub", return_value=Mock(side_effect=failure)):
                self.assertFalse(proof.verified_integration(BEFORE, AFTER))

    def test_only_current_upstream_main_push_can_ask_for_proof(self):
        for field, value in (("GITHUB_EVENT_NAME", "pull_request"), ("GITHUB_REPOSITORY", "fork/repository"),
                             ("GITHUB_REF", "refs/heads/feature"), ("GITHUB_SHA", BEFORE)):
            with patch.dict(proof.os.environ, ENV | {field: value}, clear=True), patch.object(proof, "GitHub") as api:
                self.assertFalse(proof.verified_integration(BEFORE, AFTER))
                api.assert_not_called()

    def test_api_transport_is_get_only_and_pins_github_host(self):
        with patch.object(proof.subprocess, "run", return_value=Mock(stdout=b"{}")) as run:
            self.assertEqual(proof.GitHub()("branches/main"), {})
            command = run.call_args.args[0]
            self.assertEqual(command[command.index("--method") + 1], "GET")
            self.assertEqual(command[command.index("--hostname") + 1], "github.com")
            self.assertEqual(command[-1], f"repos/{proof.REPOSITORY}/branches/main")


if __name__ == "__main__":
    unittest.main()
