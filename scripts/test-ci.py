"""Check that CI skips work only for changes and results that justify it."""

import subprocess
import unittest
from unittest.mock import patch

import ci
import ci_evidence
import products


class Routing(unittest.TestCase):
    def test_independent_changes(self):
        for path, expected in (
            ("docs/distribution.md", set()),
            ("crates/operations/src/main.rs", {"source", "operations"}),
            ("crates/remote/src/lib.rs", {"source", "remote", "bindings", "host"}),
            ("crates/bindings/python/runtime.py", {"source", "clients"}),
            ("crates/bindings/src/lib.rs", {"source", "clients", "bindings"}),
            ("crates/c/ffi.rs", {"source", "clients"}),
            # The Node package, its CLI and its consumers run only in the seven-SDK job.
            ("crates/bindings/typescript/cli.cjs", {"source", "clients"}),
            ("crates/bindings/typescript/targets.json", {"source", "clients"}),
            ("crates/bindings/typescript/tests/consumer.cjs", {"source", "clients"}),
            # Browser metadata, documentation pages and packaging never compile a module.
            ("crates/wasm/package.json", {"source", "browser"}),
            ("crates/wasm/example/bashkit/main.js", {"source", "browser"}),
            ("crates/wasm/example/live.html", {"source", "browser"}),
            ("scripts/package-browser.py", {"source", "browser"}),
            (".github/workflows/browser-artifacts.yml", {"browser"}),
            ("crates/wasm/src/input.rs", {"source", "browser", "wasm"}),
            ("crates/wasm/example/input.js", {"source", "browser", "wasm"}),
            ("crates/wasm/host/src/lib.rs", {"source", "browser", "host"}),
            ("crates/wasm/host/build.rs", {"source", "browser", "host"}),
            ("scripts/check-browser.sh", {"wasm", "host"}),
            ("src/transport/pty/mod.rs", ci.CONTRACTS | {"source", "host"}),
            ("src/graphics/mod.rs", {"source", "gpu", "wasm"}),
            ("src/observability/mod.rs", ci.CONTRACTS | ci.BROWSER_SCOPES | {"gpu", "source"}),
            ("scripts/sdk-runner-metrics.py", {"source", "clients"}),
            ("scripts/sdk-pr-artifacts.py", {"source", "clients"}),
            ("scripts/release.py", {"release"}),
            ("scripts/local_release.py", {"release"}),
            ("scripts/local_handoff.py", {"release"}),
            ("scripts/verify_local_release.py", {"release"}),
            (".github/workflows/sign-local.yml", {"release"}),
            ("scripts/local-native.sh", {"release"}),
            ("scripts/local-browser.sh", {"release"}),
            ("scripts/browser_gihon.py", {"release"}),
            ("scripts/browser_inputs.py", {"release"}),
            ("scripts/browser_stages.py", {"browser", "release"}),
            ("scripts/gihon.py", {"release"}),
            ("scripts/gihon_native_inputs.py", {"release"}),
            ("scripts/gihon_packages.py", {"release"}),
            ("scripts/local_native_gihon.py", {"release"}),
            ("scripts/check-source-consumer.sh", {"source"}),
            ("scripts/package-source.sh", {"source"}),
            ("scripts/source_inventory.py", {"source"}),
            ("crates/c/abi-policy.json", {"source", "clients"}),
            ("crates/wasm/subset-fonts.py", {"source", "browser"}),
            ("scripts/check-behavior.sh", ci.CONTRACTS | {"source"}),
            ("scripts/package_files.py", {"clients", "browser", "release"}),
            ("scripts/browser_package.py", {"browser", "release"}),
            ("scripts/native-build-env.sh",
             ci.CONTRACTS | ci.BROWSER_SCOPES | {"clients", "browser", "release"}),
            ("scripts/release_versions.py", {"clients", "browser", "release", "source"}),
            ("scripts/native_package.py", {"clients", "privacy", "release"}),
            ("scripts/artifact_privacy.py", {"privacy"}),
            ("scripts/artifact_sensitive.py", {"privacy"}),
            ("scripts/test-artifact-privacy.py", {"privacy"}),
            ("scripts/test-artifact-sensitive.py", {"privacy"}),
            ("scripts/check-native-sdks.sh", {"source", "clients"}),
            ("scripts/install-native-sdk.sh", {"release"}),
            ("Cargo.lock", ci.ROUTINE),
            ("crates/native/libghostty-vt-sys/native/inputs.rs", ci.ROUTINE),
            ("scripts/ci-vt.py", ci.ROUTINE),
            ("scripts/ci_evidence.py", ci.ROUTINE),
            ("scripts/products.py", ci.ROUTINE),
        ):
            with self.subTest(path=path):
                self.assertEqual(ci.affected([path]), expected)

    def test_release_tooling_keeps_the_union_of_a_mixed_change(self):
        self.assertEqual(ci.affected(["scripts/release.py", "crates/remote/src/lib.rs"]),
                         {"release", "source", "remote", "bindings", "host"})

    def test_private_packaging_change_does_not_build_browser_products(self):
        paths = ["scripts/gihon.py", "scripts/gihon_native_inputs.py", "scripts/gihon_packages.py",
                 "scripts/local_native_gihon.py", "scripts/local-native.sh"]
        with patch.object(ci, "git", return_value=b"\0".join(path.encode() for path in paths) + b"\0"):
            checks, _ = ci.plan("pull_request", {"pull_request": {"base": {"sha": "base"}}}, "org/repo")
        self.assertEqual(checks, {"release"})
        self.assertEqual(ci.outdated(paths), {"release"})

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
            with self.subTest(path=path):
                self.assertEqual(self.merge(path, ci.REUSABLE), expected)

    def test_merge_repeats_checks_that_no_executed_pr_job_proves(self):
        for path, proven, expected in (("src/lib.rs", ci.REUSABLE - {"gpu"}, {"gpu"}),
                                       ("src/lib.rs", ci.REUSABLE - {"source"}, {"source", "seed-vt"}),
                                       ("crates/wasm/src/input.rs", ci.REUSABLE - {"wasm"}, {"wasm"}),
                                       ("crates/c/ffi.rs", set(), {"source", "clients"})):
            with self.subTest(path=path, proven=proven):
                self.assertEqual(self.merge(path, proven), expected)

    def merge(self, path, proven):
        with patch.object(ci, "verified_merge", return_value=(9, "topic", "url")), \
                patch.object(ci, "reusable", return_value=dict.fromkeys(proven)), \
                patch.object(ci, "git", side_effect=[b"tree base head", path.encode() + b"\0"]):
            return ci.plan("push", {"before": "base"}, "org/repo")[0]

    def test_large_pr_and_moved_file(self):
        paths = [f"docs/{i}.md" for i in range(350)] + ["crates/c/old.rs", "crates/remote/new.rs"]
        self.assertEqual(ci.affected(paths), {"source", "clients", "remote", "bindings", "host"})

    def test_missing_diff_base_runs_all_linux_checks(self):
        with patch.object(ci, "git", side_effect=subprocess.CalledProcessError(128, "git diff")):
            checks, _ = ci.plan("pull_request", {"pull_request": {"base": {"sha": "missing"}}}, "org/repo")
        self.assertEqual(checks, ci.ROUTINE)

    def test_manual_validation_never_consults_pr_results(self):
        for payload, platforms in (({}, True), ({"inputs": {"mode": "full"}}, True),
                                   ({"inputs": {"mode": "release"}}, True), ({"inputs": {"mode": "linux"}}, False)):
            with self.subTest(payload=payload), patch.object(ci, "api") as api:
                checks, _ = ci.plan("workflow_dispatch", payload, "org/repo")
                self.assertEqual(checks, ci.ROUTINE | ({"platforms"} if platforms else set()))
                api.assert_not_called()

    def test_privileged_modes_only_on_upstream_main(self):
        # The platform companion must never repeat a Linux x64 build.
        for mode, expected in (("prebuild-vt", {"seed-vt"}), ("platform", {"platforms", "privacy", "release"}),
                               ("prebuild-browser", {"browser", "host", "wasm"})):
            for ref, fork in (("refs/heads/main", False), ("refs/heads/main", True), ("refs/heads/topic", False)):
                event = {"inputs": {"mode": mode}, "ref": ref, "repository": {"fork": fork}}
                with self.subTest(mode=mode, ref=ref, fork=fork):
                    if fork or ref != "refs/heads/main":
                        with self.assertRaises(ValueError):
                            ci.plan("workflow_dispatch", event, "org/repo")
                    else:
                        self.assertEqual(ci.plan("workflow_dispatch", event, "org/repo")[0], expected)


class MergeProof(unittest.TestCase):
    def setUp(self):
        self.repo = "org/repo"
        self.run = dict(event="pull_request", status="completed", conclusion="success", head_sha="head",
                        path=".github/workflows/ci.yml", head_repository={"full_name": self.repo}, head_branch="topic",
                        display_title="PR #9 / " + "a" * 40, html_url="https://github.com/org/repo/actions/runs/9")
        self.tested = {"parents": [{"sha": "base"}, {"sha": "head"}], "tree": {"sha": "tree"}}

    def proof(self, before="base", parents=("base", "head"), tree="tree", **changes):
        replies = [{"workflow_runs": [self.run | changes]}, self.tested]
        with patch.object(ci, "api", side_effect=replies):
            return ci.verified_merge(self.repo, before, list(parents), tree)

    def test_exact_merge_only(self):
        self.assertEqual(self.proof(), (9, "topic", self.run["html_url"]))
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


REPO = "org/repo"


class GitHub:
    """Answer the evidence API for runs that each tested one tree, given newest first."""

    def __init__(self, *runs):
        self.runs = {number: run for number, run in zip(range(len(runs), 0, -1), runs)}

    def __call__(self, path):
        path = path.removeprefix(f"repos/{REPO}/")
        if path.startswith("actions/workflows/ci.yml/runs?"):
            return {"workflow_runs": [self.run(number) for number in self.runs]}
        if path.startswith("actions/runs/"):
            _, _, number, *rest = path.split("/")
            run = self.runs[int(number)]
            if rest[0].startswith("artifacts?name="):
                name = rest[0].partition("=")[2]
                available = run.get("artifacts", [f"native-sdk-baseline-linux-x86_64-glibc-{int(number):040}"])
                return {"artifacts": [self.artifact(int(number), name) | run.get("artifact", {})]
                        if name in available else []}
            jobs = run["jobs"] if rest[1] == str(run.get("attempt", 1)) else run["earlier"]
            jobs = [dict(id=1, name=name, conclusion=result, steps=steps, run_id=int(number),
                         run_attempt=int(rest[1]), head_sha=f"head{number}")
                    for name, (result, steps) in jobs.items()]
            return {"jobs": jobs, "total_count": len(jobs) + run.get("missing_jobs", 0)}
        kind, sha = path.removeprefix("git/").split("/")
        number = int(sha.partition("?")[0].removeprefix("tree"))
        run = self.runs[number]
        if kind == "commits":
            return {"tree": {"sha": f"tree{number}"},
                    "parents": [{"sha": "base"}, {"sha": run.get("merged", f"head{number}")}]}
        return {"truncated": run.get("truncated", False), "tree": [
            {"path": name, "mode": mode, "sha": blob, "type": "blob"} for name, (mode, blob) in run["tree"].items()]}

    def run(self, number):
        commit = f"{number:040}"
        return dict(id=number, event="pull_request", path=ci_evidence.WORKFLOW, head_branch="topic",
                    head_sha=f"head{number}", head_repository={"full_name": REPO}, html_url="url",
                    run_attempt=self.runs[number].get("attempt", 1), display_title=f"PR #9 / {commit}",
                    referenced_workflows=[{"sha": commit, "ref": "refs/pull/9/merge"}],
                    ) | self.runs[number].get("run", {})

    def artifact(self, number, name):
        return dict(id=70 + number, name=name, expired=False, digest="sha256:" + "a" * 64,
                    workflow_run={"id": number, "head_sha": f"head{number}"})


def steps(pr_only=()):
    markers = {name: "success" if name in pr_only else "skipped"
               for name in (products.PR_VT_STEP, products.PR_SDK_STEP)}
    return [{"name": name, "conclusion": conclusion} for name, conclusion in markers.items()]


def scoped(result, scopes, **options):
    check = products.CHECKS[scopes.split(",")[0]]
    ran = {"name": check.scopes + scopes, "conclusion": result}
    return {check.job: (result, [ran, *steps(**options)])}


def contracts(result, groups="bindings,core,operations,remote", **options):
    return scoped(result, groups, **options)


def job(check, result, **options):
    return {products.CHECKS[check].job: (result, steps(**options))}


class PriorResults(unittest.TestCase):
    TREE = {"src/lib.rs": ("100644", "1"), "crates/remote/src/lib.rs": ("100644", "1"),
            "crates/bindings/swift/Client.swift": ("100644", "1")}
    CHECKS = ci.CONTRACTS | {"source", "gpu", "clients"}

    def reused(self, *runs, tree=TREE, checks=CHECKS, **options):
        with patch.object(ci_evidence, "api", side_effect=GitHub(*runs)), \
                patch.object(ci_evidence, "current_files", return_value=tree):
            proven = ci.reusable(checks, REPO, 9, "topic", current_run=99, **options)
            return {check: run.id for check, run in proven.items()}

    def test_failed_run_keeps_its_unaffected_successes(self):
        before = self.TREE | {"crates/bindings/swift/Client.swift": ("100644", "0")}
        failed = dict(tree=before, jobs=contracts("success") | job("gpu", "success")
                      | job("source", "success") | job("clients", "failure"))
        self.assertEqual(self.reused(failed), dict.fromkeys(ci.CONTRACTS | {"gpu"}, 1))

    def test_change_since_the_executed_merge_counts_across_skipping_runs(self):
        # Run 2 skipped the SDK job. Its tree equals the current one, but only run 1 tested clients.
        skipped = dict(tree=self.TREE, jobs=job("clients", "skipped") | job("gpu", "cancelled"))
        tested = dict(tree=self.TREE | {"crates/c/ffi.rs": ("100644", "0")},
                      jobs=job("clients", "success") | job("gpu", "success"))
        self.assertEqual(self.reused(skipped, tested), {"gpu": 1})

    def test_only_the_executed_contract_groups_are_proven(self):
        self.assertEqual(self.reused(dict(tree=self.TREE, jobs=contracts("success", "bindings,remote"))),
                         {"bindings": 1, "remote": 1})
        unnamed = {products.CHECKS["core"].job:
                   ("success", [{"name": "Run the selected contracts", "conclusion": "success"}])}
        self.assertEqual(self.reused(dict(tree=self.TREE, jobs=unnamed)), {})

    def test_browser_scopes_are_proven_separately(self):
        checks = {"browser", "wasm", "host"}
        self.assertEqual(self.reused(dict(tree=self.TREE, jobs=scoped("success", "wasm")), checks=checks), {"wasm": 1})
        changed = self.TREE | {"crates/wasm/host/src/lib.rs": ("100644", "0")}
        self.assertEqual(self.reused(dict(tree=changed, jobs=scoped("success", "host,wasm")), checks=checks),
                         {"wasm": 1})

    def test_newer_failure_on_equivalent_content_blocks_an_older_success(self):
        success = dict(tree=self.TREE, jobs=job("gpu", "success"))
        for result in ("failure", "timed_out", None):
            with self.subTest(result=result):
                self.assertEqual(self.reused(dict(tree=self.TREE, jobs=job("gpu", result)), success), {})
        # A failure on other content does not contradict the older result.
        other = dict(tree=self.TREE | {"src/lib.rs": ("100644", "0")}, jobs=job("gpu", "failure"))
        self.assertEqual(self.reused(other, success), {"gpu": 1})

    def test_changed_ci_rules_reuse_nothing(self):
        for path in ("scripts/ci.py", "scripts/products.py", ".github/workflows/ci.yml",
                     ".github/actions/ghostty-vt/action.yml"):
            with self.subTest(path=path):
                run = dict(tree=self.TREE | {path: ("100644", "0")}, jobs=contracts("success") | job("gpu", "success"))
                self.assertEqual(self.reused(run), {})

    def test_changed_compiled_inputs_outdate_results_that_selection_ignores(self):
        for path, kept in (("src/lib.rs", set()), ("src/graphics/mod.rs", set()), ("resources/ghostty/NOTICE.txt", set()),
                           ("crates/remote/src/lib.rs", {"core", "gpu"}),
                           ("crates/bindings/src/lib.rs", {"core", "remote", "operations", "gpu"}),
                           ("crates/c/terminal_engine.h", ci.CONTRACTS | {"gpu"}),
                           ("crates/bindings/typescript/package.mjs", ci.CONTRACTS | {"gpu"}),
                           ("scripts/artifact_privacy.py", self.CHECKS - {"clients"}),
                           ("scripts/new-helper.sh", ci.CONTRACTS | {"gpu"}),
                           ("scripts/release.py", self.CHECKS), ("docs/distribution.md", self.CHECKS),
                           ("crates/operations/src/main.rs", {"core", "remote", "bindings", "gpu", "clients"})):
            with self.subTest(path=path):
                self.assertEqual(self.CHECKS - ci.outdated([path]), kept)

    def test_slow_lookup_costs_reuse_only(self):
        success = dict(tree=self.TREE, jobs=job("gpu", "success"))
        with patch.object(ci_evidence, "LOOKUP_SECONDS", -1):
            self.assertEqual(self.reused(success), {})

    def test_unproven_provenance_is_not_evidence(self):
        success = dict(tree=self.TREE, jobs=job("gpu", "success"))
        self.assertEqual(self.reused(success), {"gpu": 1})
        commit = f"{1:040}"
        for change in (dict(run=dict(head_repository={"full_name": "fork/repo"})), dict(run=dict(head_repository=None)),
                       dict(run=dict(event="push")), dict(run=dict(path="other.yml")),
                       dict(run=dict(head_branch="other")), dict(run=dict(id=99)),
                       dict(run=dict(display_title=f"PR #8 / {commit}")),
                       dict(run=dict(referenced_workflows=[])),
                       dict(run=dict(referenced_workflows=[{"sha": "f" * 40, "ref": "refs/pull/9/merge"}])),
                       dict(run=dict(referenced_workflows=[{"sha": commit, "ref": "refs/pull/8/merge"}])),
                       dict(merged="other head"), dict(truncated=True), dict(missing_jobs=1)):
            with self.subTest(change=change):
                self.assertEqual(self.reused(success | change), {})

    def test_clients_need_the_baseline_of_their_run(self):
        success = dict(tree=self.TREE, jobs=job("clients", "success"))
        self.assertEqual(self.reused(success), {"clients": 1})
        for change in (dict(artifacts=[]), dict(artifact={"expired": True})):
            with self.subTest(change=change):
                self.assertEqual(self.reused(success | change), {})

    def test_merge_refuses_results_that_used_pr_only_caches(self):
        def run(vt=(), jobs=None, **options):
            producer = {ci.VT_JOB: ("success", steps(pr_only=vt))}
            return dict(tree=self.TREE, jobs=producer | (jobs or contracts("success", **options)
                        | job("clients", "success", **options) | job("source", "success", **options)))

        everything = ci.CONTRACTS | {"clients", "source"}
        unmarked = {name: (result, []) for name, (result, _) in job("clients", "success").items()}
        for case, expected in ((run(), everything), (run(vt=[products.PR_VT_STEP]), {"source"}),
                               (run(pr_only=[products.PR_VT_STEP]), {"source"}),
                               (run(pr_only=[products.PR_SDK_STEP]), everything - {"clients"}),
                               (run(jobs=unmarked), set())):
            with self.subTest(expected=expected):
                self.assertEqual(self.reused(case, merged=True).keys(), expected)
                self.assertEqual(self.reused(case).keys(), everything if len(case["jobs"]) > 2 else {"clients"})


class SDKArtifact(unittest.TestCase):
    TREE = {"src/lib.rs": ("100644", "1")}
    SDK_JOB = products.CHECKS["clients"].job
    UPLOADED = {SDK_JOB: ("failure", [{"name": ci_evidence.SDK_UPLOAD_STEP, "conclusion": "success"}])}
    NOT_UPLOADED = {SDK_JOB: ("failure", [{"name": ci_evidence.SDK_UPLOAD_STEP, "conclusion": "skipped"}])}

    def found(self, *runs, run_id=99, attempt=1):
        with patch.object(ci_evidence, "api", side_effect=GitHub(*runs)), \
                patch.object(ci_evidence, "current_files", return_value=self.TREE):
            return ci_evidence.sdk_artifact(REPO, 9, "topic", run_id, attempt).get("artifact_id")

    def test_failed_gate_supplies_only_its_successful_upload(self):
        run = dict(tree=self.TREE, jobs=self.UPLOADED, artifacts=["sdk-pr-resume-1-1"])
        self.assertEqual(self.found(run), 71)
        for change in (dict(jobs=self.NOT_UPLOADED), dict(artifacts=[]), dict(artifact={"expired": True}),
                       dict(artifact={"digest": None}),
                       dict(artifact={"workflow_run": {"id": 5, "head_sha": "head1"}}),
                       dict(tree=self.TREE | {".github/workflows/native-sdk.yml": ("100644", "0")}),
                       dict(tree=self.TREE | {"scripts/check-native-sdks.sh": ("100644", "0")})):
            with self.subTest(change=change):
                self.assertIsNone(self.found(run | change))

    def test_rerun_resumes_from_its_own_earlier_attempt(self):
        run = dict(tree=self.TREE, attempt=2, jobs=self.NOT_UPLOADED, earlier=self.UPLOADED,
                   artifacts=["sdk-pr-resume-1-1"])
        self.assertEqual(self.found(run, run_id=1, attempt=2), 71)
        self.assertIsNone(self.found(run, run_id=1, attempt=1))


if __name__ == "__main__":
    unittest.main()
