"""Check that CI skips work only for changes and results that justify it."""

import subprocess
import unittest
from unittest.mock import patch

import ci


class Routing(unittest.TestCase):
    def test_independent_changes(self):
        for path, expected in (
            ("docs/distribution.md", set()),
            ("crates/operations/src/main.rs", {"source", "operations"}),
            ("crates/remote/src/lib.rs", {"source", "remote", "bindings"}),
            ("crates/bindings/python/runtime.py", {"source", "clients"}),
            ("crates/bindings/src/lib.rs", {"source", "clients", "bindings"}),
            ("crates/c/ffi.rs", {"source", "clients"}),
            ("crates/wasm/package.json", {"source", "browser"}),
            ("src/graphics/mod.rs", {"source", "gpu"}),
            ("src/observability/mod.rs", ci.CONTRACTS | {"gpu", "source"}),
            ("scripts/browser_package.py", {"source", "clients", "browser"}),
            ("scripts/sdk-runner-metrics.py", {"source", "clients"}),
            ("scripts/release.py", {"source", "clients", "browser", "privacy"}),
            ("scripts/local_release.py", {"source", "clients", "browser", "privacy"}),
            ("scripts/local_handoff.py", {"source", "clients", "browser", "privacy"}),
            ("scripts/verify_local_release.py", {"source", "clients", "browser", "privacy"}),
            (".github/workflows/sign-local.yml", {"source", "clients", "browser", "privacy"}),
            ("scripts/artifact_privacy.py", {"privacy"}),
            ("scripts/artifact_sensitive.py", {"privacy"}),
            ("scripts/test-artifact-privacy.py", {"privacy"}),
            ("scripts/test-artifact-sensitive.py", {"privacy"}),
            ("scripts/local-native.sh", {"source", "clients"}),
            ("scripts/local-native-container.sh", {"source", "clients"}),
            ("scripts/local-native.Dockerfile", {"source", "clients"}),
            ("scripts/local_native_inputs.py", {"source", "clients"}),
            ("scripts/local-browser.sh", {"source", "browser"}),
            ("scripts/local_browser.py", {"source", "browser"}),
            ("scripts/native_distributions.py", {"source", "clients"}),
            ("scripts/install-native-sdk.sh", {"source", "clients"}),
            ("Cargo.lock", ci.ROUTINE),
            ("crates/native/libghostty-vt-sys/native/inputs.rs", ci.ROUTINE),
            ("scripts/ci-vt.py", ci.ROUTINE),
        ):
            with self.subTest(path=path):
                self.assertEqual(ci.affected([path]), expected)

    def test_vt_sharing_counts_jobs_not_contract_groups(self):
        self.assertEqual(ci.vt_mode(ci.CONTRACTS | {"source"}), "")
        self.assertEqual(ci.vt_mode({"clients", "source"}), "")
        self.assertEqual(ci.vt_mode({"gpu", "core"}), "share")
        self.assertEqual(ci.vt_mode({"gpu", "clients"}), "share")
        self.assertEqual(ci.vt_mode(ci.ROUTINE), "share")

    def test_identical_merge_can_seed_vt_without_repeating_checks(self):
        for path, expected in (("crates/native/libghostty-vt-sys/native/inputs.rs", {"seed-vt"}),
                               ("scripts/ci-vt.py", {"seed-vt"}), ("src/lib.rs", {"seed-vt"}),
                               ("crates/wasm/package.json", set()), ("README.md", set())):
            with self.subTest(path=path), patch.object(ci, "verified_merge", return_value="url"), \
                    patch.object(ci, "git", side_effect=[b"tree base head", path.encode() + b"\0"]):
                checks, _ = ci.plan("push", {"before": "base"}, "org/repo")
                self.assertEqual(checks, expected)

    def test_large_pr_and_moved_file(self):
        paths = [f"docs/{i}.md" for i in range(350)] + ["crates/c/old.rs", "crates/remote/new.rs"]
        self.assertEqual(ci.affected(paths), {"source", "clients", "remote", "bindings"})

    def test_missing_diff_base_runs_all_linux_checks(self):
        with patch.object(ci, "git", side_effect=subprocess.CalledProcessError(128, "git diff")):
            checks, _ = ci.plan("pull_request", {"pull_request": {"base": {"sha": "missing"}}}, "org/repo")
        self.assertEqual(checks, ci.ROUTINE)

    def test_manual_validation_never_consults_pr_results(self):
        self.assertEqual(ci.plan("workflow_dispatch", {}, "org/repo")[0], ci.ROUTINE)

    def test_prebuild_only_on_upstream_main(self):
        for ref, fork in (("refs/heads/main", False), ("refs/heads/main", True), ("refs/heads/topic", False)):
            event = {"inputs": {"mode": "prebuild-vt"}, "ref": ref, "repository": {"fork": fork}}
            if fork or ref != "refs/heads/main":
                with self.assertRaises(ValueError):
                    ci.plan("workflow_dispatch", event, "org/repo")
            else:
                self.assertEqual(ci.plan("workflow_dispatch", event, "org/repo")[0], {"seed-vt"})


class MergeProof(unittest.TestCase):
    def setUp(self):
        self.repo = "org/repo"
        self.run = dict(event="pull_request", status="completed", conclusion="success", head_sha="head",
                        path=".github/workflows/ci.yml", head_repository={"full_name": self.repo},
                        display_title="PR #9 / " + "a" * 40, html_url="https://github.com/org/repo/actions/runs/9")
        self.tested = {"parents": [{"sha": "base"}, {"sha": "head"}], "tree": {"sha": "tree"}}

    def proof(self, before="base", parents=("base", "head"), tree="tree", **changes):
        replies = [{"workflow_runs": [self.run | changes]}, self.tested]
        with patch.object(ci, "api", side_effect=replies):
            return ci.verified_merge(self.repo, before, list(parents), tree)

    def test_exact_merge_only(self):
        self.assertEqual(self.proof(), self.run["html_url"])
        for mismatch in (dict(tree="conflict resolution"), dict(before="other"),
                         dict(before="new", parents=("new", "head")), dict(parents=("base",)),
                         dict(head_sha="other"), dict(head_repository={"full_name": "fork/repo"}),
                         dict(path="another.yml"), dict(event="push"), dict(display_title="PR #9"),
                         dict(status="in_progress"), dict(head_repository=None),
                         dict(conclusion="failure"), dict(conclusion=None), dict(conclusion="cancelled")):
            with self.subTest(mismatch=mismatch):
                self.assertIsNone(self.proof(**mismatch))

    def test_newer_failure_blocks_an_older_success(self):
        runs = [self.run | {"conclusion": "failure"}, self.run]
        with patch.object(ci, "api", side_effect=[{"workflow_runs": runs}, self.tested]):
            self.assertIsNone(ci.verified_merge(self.repo, "base", ["base", "head"], "tree"))

    def test_missing_commit_cannot_suppress_push_checks(self):
        with patch.object(ci, "api", side_effect=[{"workflow_runs": [self.run]}, OSError("missing commit")]):
            self.assertIsNone(ci.verified_merge(self.repo, "base", ["base", "head"], "tree"))


if __name__ == "__main__":
    unittest.main()
