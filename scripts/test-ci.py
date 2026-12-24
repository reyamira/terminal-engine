"""Check that CI skips work only for changes and results that justify it."""

import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, patch

import ci
import ci_evidence
import ci_graph
import gihon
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
            ("scripts/gihon.py", ci.ROUTINE),
            ("scripts/gihon_native_inputs.py", {"clients", "release"}),
            ("scripts/gihon_packages.py", {"clients", "release"}),
            ("scripts/gihon_history.py", {"clients", "release"}),
            ("scripts/release_checks.py", {"release"}),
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
            ("scripts/ci_graph.py", ci.ROUTINE),
            ("scripts/ci_preflight.py", {"browser", "privacy", "release"}),
            # No PR allocates the hosts of these checks.
            ("scripts/native_platforms.py", {"release"}),
            ("scripts/gpu_products.py", {"release"}),
            (".github/workflows/gihon-plan.yml", ci.ROUTINE),
            (".github/actions/gihon/action.yml", ci.ROUTINE),
            ("scripts/products.py", ci.ROUTINE),
        ):
            with self.subTest(path=path):
                self.assertEqual(ci.affected([path]), expected)

    def test_release_tooling_keeps_the_union_of_a_mixed_change(self):
        self.assertEqual(ci.affected(["scripts/release.py", "crates/remote/src/lib.rs"]),
                         {"release", "source", "remote", "bindings", "host"})

    def test_local_packaging_change_builds_nothing(self):
        paths = ["scripts/browser_gihon.py", "scripts/local_release.py", "scripts/local-native.sh"]
        with patch.object(ci, "git", return_value=b"\0".join(path.encode() for path in paths) + b"\0"):
            checks, _ = ci.plan("pull_request", {"pull_request": {"base": {"sha": "base"}}}, "org/repo")
        self.assertEqual(checks, {"release"})
        self.assertEqual(ci.outdated(paths), {"release"})

    def test_identical_merge_can_renew_vt_without_repeating_checks(self):
        # The PR can have reused its own receipts of build-free checks, so main repeats those.
        quick = {"browser", "privacy", "release"}
        for path, expected in (("crates/native/libghostty-vt-sys/native/inputs.rs", {"vt"} | quick),
                               ("scripts/ci-vt.py", {"vt"} | quick), ("src/lib.rs", {"vt"}),
                               ("crates/wasm/package.json", {"browser"}), ("README.md", set())):
            with self.subTest(path=path):
                self.assertEqual(self.merge(path, ci.REUSABLE), expected)

    def test_merge_repeats_checks_that_no_executed_pr_job_proves(self):
        for path, proven, expected in (("src/lib.rs", ci.REUSABLE - {"gpu"}, {"gpu"}),
                                       ("src/lib.rs", ci.REUSABLE - {"source"}, {"source", "vt"}),
                                       ("crates/wasm/src/input.rs", ci.REUSABLE - {"wasm"}, {"browser", "wasm"}),
                                       ("crates/c/ffi.rs", set(), {"source", "clients"})):
            with self.subTest(path=path, proven=proven):
                self.assertEqual(self.merge(path, proven), expected)

    def merge(self, path, proven):
        with patch.object(ci, "verified_merge", return_value=(9, "topic", "url")), \
                patch.object(ci, "merge_evidence", return_value=set(proven)), \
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
        full = ci.ROUTINE | {"platforms"}
        # A release builds and checks the browser archives instead of the browser checks.
        for payload, expected in (({}, full), ({"inputs": {"mode": "full"}}, full), ({"inputs": {"mode": "linux"}}, ci.ROUTINE),
                                  ({"inputs": {"mode": "release"}},
                                   full - {"browser", "host", "wasm"} | {"archives"})):
            with self.subTest(payload=payload), patch.object(ci, "api") as api:
                checks, _ = ci.plan("workflow_dispatch", payload, "org/repo")
                self.assertEqual(checks, expected)
                api.assert_not_called()

    def test_privileged_modes_only_on_upstream_main(self):
        # The platform companion must never repeat a Linux x64 build.
        for mode, expected in (("prebuild-vt", {"vt"}), ("platform", {"platforms", "privacy", "release"}),
                               ("prebuild-browser", {"browser", "host", "wasm"})):
            for ref, fork in (("refs/heads/main", False), ("refs/heads/main", True), ("refs/heads/topic", False)):
                event = {"inputs": {"mode": mode}, "ref": ref, "repository": {"fork": fork}}
                with self.subTest(mode=mode, ref=ref, fork=fork):
                    if fork or ref != "refs/heads/main":
                        with self.assertRaises(ValueError):
                            ci.plan("workflow_dispatch", event, "org/repo")
                    else:
                        self.assertEqual(ci.plan("workflow_dispatch", event, "org/repo")[0], expected)


class Required(unittest.TestCase):
    """Every check of an event becomes a product, so the fan-in can require it."""

    def test_checks_select_their_products(self):
        planning = "preflight_planning"
        for checks, expected in (
                (set(), {planning}),
                ({"source"}, {planning, "source"}),
                ({"vt"}, {planning, "vt", "vt_example"}),
                ({"core", "privacy"}, {planning, "core", "vt_example", "preflight_privacy"}),
                ({"clients"}, {planning, "clients", "vt_example", "preflight_c_abi"}),
                ({"platforms"}, {planning, "native_linux_arm64", "native_macos_arm64", "native_musl_x64", "gpu_metal"}),
                ({"archives"}, {planning, "browser_archives"})):
            with self.subTest(checks=checks):
                self.assertEqual(ci.required(checks), expected)

    def test_intel_needs_an_explicit_request(self):
        self.assertEqual(ci.required({"platforms"}, intel=True) - ci.required({"platforms"}), {"native_macos_x64"})
        self.assertEqual(ci.required({"core"}, intel=True), ci.required({"core"}))

    def test_every_product_that_must_run_starts_a_job(self):
        def started(*products):
            return {name for name, value in ci.jobs(set(products)).items() if value}
        self.assertEqual(started("preflight_planning"), {"preflight"})
        everything = ci.required(ci.ROUTINE | {"platforms", "archives"}, intel=True) | {"vt"}
        self.assertEqual(started(*everything), set(ci.jobs(set())))
        for product in everything - {name for name in everything if name.startswith("preflight_")}:
            with self.subTest(product=product):
                self.assertEqual(len(started(product) - {"any"}), 1)
                self.assertIn("any", started(product))

    def test_results_of_matrix_jobs_and_called_workflows_count(self):
        a, b, c = ({"artifact": name} for name in "abc")
        needs = {"plan": {"outputs": {"request": "{}", "result": json.dumps(a)}}, "skipped": {"outputs": {}},
                 "matrix": {"outputs": {"result_linux": json.dumps(b), "result_macos": ""}},
                 "called": {"outputs": {"results": json.dumps([None, c]), "package_id": "7"}}}
        self.assertEqual(ci.job_results(needs), [a, b, c])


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


class MergeEvidence(unittest.TestCase):
    TREE = {"src/lib.rs": ("100644", "1"), "crates/remote/src/lib.rs": ("100644", "1"),
            "crates/bindings/swift/Client.swift": ("100644", "1")}
    CHECKS = ci.CONTRACTS | {"source", "gpu", "clients"}

    def reused(self, *runs, tree=TREE, checks=CHECKS):
        with patch.object(ci_evidence, "api", side_effect=GitHub(*runs)), \
                patch.object(ci_evidence, "current_files", return_value=tree):
            return ci.merge_evidence(checks, REPO, 9, "topic")

    def test_failed_run_keeps_its_unaffected_successes(self):
        before = self.TREE | {"crates/bindings/swift/Client.swift": ("100644", "0")}
        failed = dict(tree=before, jobs=contracts("success") | job("gpu", "success")
                      | job("source", "success") | job("clients", "failure"))
        self.assertEqual(self.reused(failed), ci.CONTRACTS | {"gpu"})

    def test_change_since_the_executed_merge_counts_across_skipping_runs(self):
        # Run 2 skipped the SDK job. Its tree equals the current one, but only run 1 tested clients.
        skipped = dict(tree=self.TREE, jobs=job("clients", "skipped") | job("gpu", "cancelled"))
        tested = dict(tree=self.TREE | {"crates/c/ffi.rs": ("100644", "0")},
                      jobs=job("clients", "success") | job("gpu", "success"))
        self.assertEqual(self.reused(skipped, tested), {"gpu"})

    def test_only_the_executed_contract_groups_are_proven(self):
        self.assertEqual(self.reused(dict(tree=self.TREE, jobs=contracts("success", "bindings,remote"))),
                         {"bindings", "remote"})
        unnamed = {products.CHECKS["core"].job:
                   ("success", [{"name": "Run the selected contracts", "conclusion": "success"}])}
        self.assertEqual(self.reused(dict(tree=self.TREE, jobs=unnamed)), set())

    def test_browser_scopes_are_proven_separately(self):
        checks = {"browser", "wasm", "host"}
        self.assertEqual(self.reused(dict(tree=self.TREE, jobs=scoped("success", "wasm")), checks=checks), {"wasm"})
        changed = self.TREE | {"crates/wasm/host/src/lib.rs": ("100644", "0")}
        self.assertEqual(self.reused(dict(tree=changed, jobs=scoped("success", "host,wasm")), checks=checks),
                         {"wasm"})

    def test_newer_failure_on_equivalent_content_blocks_an_older_success(self):
        success = dict(tree=self.TREE, jobs=job("gpu", "success"))
        for result in ("failure", "timed_out", None):
            with self.subTest(result=result):
                self.assertEqual(self.reused(dict(tree=self.TREE, jobs=job("gpu", result)), success), set())
        # A failure on other content does not contradict the older result.
        other = dict(tree=self.TREE | {"src/lib.rs": ("100644", "0")}, jobs=job("gpu", "failure"))
        self.assertEqual(self.reused(other, success), {"gpu"})

    def test_changed_ci_rules_reuse_nothing(self):
        for path in ("scripts/ci.py", "scripts/products.py", ".github/workflows/ci.yml",
                     ".github/actions/gihon/action.yml"):
            with self.subTest(path=path):
                run = dict(tree=self.TREE | {path: ("100644", "0")}, jobs=contracts("success") | job("gpu", "success"))
                self.assertEqual(self.reused(run), set())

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
            self.assertEqual(self.reused(success), set())

    def test_unproven_provenance_is_not_evidence(self):
        success = dict(tree=self.TREE, jobs=job("gpu", "success"))
        self.assertEqual(self.reused(success), {"gpu"})
        commit = f"{1:040}"
        for change in (dict(run=dict(head_repository={"full_name": "fork/repo"})), dict(run=dict(head_repository=None)),
                       dict(run=dict(event="push")), dict(run=dict(path="other.yml")),
                       dict(run=dict(head_branch="other")),
                       dict(run=dict(display_title=f"PR #8 / {commit}")),
                       dict(run=dict(referenced_workflows=[])),
                       dict(run=dict(referenced_workflows=[{"sha": "f" * 40, "ref": "refs/pull/9/merge"}])),
                       dict(run=dict(referenced_workflows=[{"sha": commit, "ref": "refs/pull/8/merge"}])),
                       dict(merged="other head"), dict(truncated=True), dict(missing_jobs=1)):
            with self.subTest(change=change):
                self.assertEqual(self.reused(success | change), set())

    def test_clients_need_the_baseline_of_their_run(self):
        success = dict(tree=self.TREE, jobs=job("clients", "success"))
        self.assertEqual(self.reused(success), {"clients"})
        for change in (dict(artifacts=[]), dict(artifact={"expired": True})):
            with self.subTest(change=change):
                self.assertEqual(self.reused(success | change), set())

    def test_results_that_used_pr_only_products_prove_nothing(self):
        def run(jobs=None, **options):
            return dict(tree=self.TREE, jobs=jobs or contracts("success", **options)
                        | job("clients", "success", **options) | job("source", "success", **options))

        everything = ci.CONTRACTS | {"clients", "source"}
        unmarked = {name: (result, []) for name, (result, _) in job("clients", "success").items()}
        for case, expected in ((run(), everything), (run(pr_only=[products.PR_VT_STEP]), {"source"}),
                               (run(pr_only=[products.PR_SDK_STEP]), everything - {"clients"}),
                               (run(jobs=unmarked), set())):
            with self.subTest(expected=expected):
                self.assertEqual(self.reused(case), expected)


class FakeGihon:
    """Hold named artifacts by pin. Report the products whose artifact equals the current one as reusable."""

    def __init__(self, work, current, stores):
        self.work, self.current, self.stores = work, current, stores

    def declare(self, products):
        self.products = products

    def schedule(self, output, products=(), base=()):
        reusable = [name for pin in base for name, key in self.stores[pin].items() if key.split()[0] == self.current]
        return {"digest": "plan", "reusable": reusable}

    def receive(self, pin, products, _bundle):
        if pin not in self.stores or set(products) != self.stores[pin].keys():
            raise ValueError("wrong bundle")
        return {"digest": pin, "manifest": {"artifacts": {name: {"id": key} for name, key in self.stores[pin].items()}}}

    def export(self, pin, products, _output, _checkpoint=False):
        self.exported = pin, list(products)
        return {"digest": "subset"}


class Reuse(unittest.TestCase):
    """The hosted plan decides from receipts, never from job names or logs."""

    def request(self, records, wanted=("core", "gpu"), scope="pr", fresh=False, rebuild=()):
        with tempfile.TemporaryDirectory() as temporary:
            work = Path(temporary)
            stores = {}
            for name, artifacts in records.items():
                stores[f"pin{name}"] = artifacts
                (work / name).mkdir()
                (work / name / "products.json").write_text(json.dumps(sorted(artifacts)))
            gihon = FakeGihon(work, "now", stores)
            selection = {"wanted": list(wanted), "fresh": fresh, "scope": scope, "rebuild": list(rebuild),
                         "context": {}, "image": "image"}
            declared = {"vt": {}, "source": {}, **{name: {"dependencies": ["vt"]} for name in ("core", "gpu")}}
            with patch.multiple(ci_graph, PLAN=work / "plan", RECORDS=work, declarations=lambda *_: declared), \
                    patch.object(ci_graph, "session") as session:
                session.return_value.__enter__.return_value = gihon
                return ci_graph.schedule(selection, {name: f"gihon-ci-{name}-pin{name}" for name in records})

    def test_receipts_for_unchanged_inputs_replace_their_checks(self):
        request = self.request({"main": {"vt": "now", "core": "now", "gpu": "old"}})
        self.assertEqual((request["run"], request["base"]["products"]), (["gpu"], ["core", "vt"]))
        self.assertFalse(request["vt_pr_only"])

    def test_missing_vt_is_built_only_for_a_check_that_uses_it(self):
        self.assertEqual(self.request({})["run"], ["core", "gpu", "vt"])
        self.assertEqual(self.request({}, wanted=["source"])["run"], ["source"])
        self.assertIsNone(self.request({})["base"])

    def test_explicit_fresh_run_repeats_checks_with_the_vt_of_main_only(self):
        proven = {"vt": "now", "core": "now", "gpu": "now"}
        request = self.request({"main": proven}, fresh=True)
        self.assertEqual((request["run"], request["base"]["products"]), (["core", "gpu"], ["vt"]))
        self.assertEqual(self.request({"pr": proven}, fresh=True)["run"], ["core", "gpu", "vt"])
        self.assertEqual(self.request({"main": proven}, wanted=["vt"], fresh=True, rebuild=["vt"])["run"], ["vt"])

    def test_vt_that_only_the_pr_built_is_marked_for_the_merge(self):
        main, own = {"vt": "now main"}, {"vt": "now own", "core": "now"}
        self.assertTrue(self.request({"main": {"vt": "old"}, "pr": own})["vt_pr_only"])
        self.assertTrue(self.request({"main": main, "pr": own})["vt_pr_only"])
        self.assertFalse(self.request({"main": main, "pr": {"vt": "now main", "core": "now"}})["vt_pr_only"])

    def test_undeclared_product_stops_the_plan(self):
        with self.assertRaisesRegex(ValueError, "unknown"):
            self.request({}, wanted=["unknown"])

    def test_damaged_record_costs_only_reuse(self):
        with patch.object(FakeGihon, "receive", side_effect=ValueError("damaged")):
            self.assertEqual(self.request({"main": {"core": "now"}})["run"], ["core", "gpu", "vt"])


    def test_record_keeps_only_receipts_with_tools_that_a_plan_job_knows(self):
        def kept(**images):
            results = [{"products": [name], "image": image} for name, image in images.items()]
            declared = {name: {"dependencies": ["vt"]} for name in ("clients", "core")} | {
                name: {} for name in ("source", "vt", "wasm", "native_linux_arm64")}
            return ci_graph.recordable({"image": "now"}, results, declared, declared)
        self.assertEqual(kept(core="now", source="now", vt="now", clients="now", wasm="now"), ["core", "source", "vt"])
        self.assertEqual(kept(core="other"), ["source", "vt"])
        # A receipt depends on its exact VT build, so it cannot stay without it.
        self.assertEqual(kept(vt="other"), ["source"])

    def test_only_a_partial_rerun_of_the_same_plan_gets_unfinished_work(self):
        request = {"artifact": "ci-plan-1"}
        with tempfile.TemporaryDirectory() as temporary, patch.object(ci_graph, "PROGRESS", Path(temporary)), \
                patch.dict(ci_graph.os.environ, GITHUB_RUN_ID="7"):
            Path(temporary, "products.json").write_text('["core"]')
            gihon = Mock()
            gihon.receive.return_value = {"digest": "pin"}
            key = ci_graph.progress_key(request, "contracts", "pin")
            self.assertEqual(ci_graph.read_progress(gihon, key, request, "contracts"), ["pin"])
            for other, slot in (({"artifact": "ci-plan-2"}, "contracts"), (request, "gpu"), (None, "contracts")):
                with self.subTest(request=other, slot=slot):
                    self.assertEqual(ci_graph.read_progress(gihon, key, other, slot), [])
            gihon.receive.side_effect = ValueError("damaged")
            self.assertEqual(ci_graph.read_progress(gihon, key, request, "contracts"), [])


class LocalRun(unittest.TestCase):
    def test_edit_during_a_run_refuses_the_result(self):
        def check(**current):
            gihon = Mock()
            gihon.run.return_value = {"products": {name: {"key": key} for name, key in current.items()}}
            build = {"manifest": {"artifacts": {"wasm": {"key": "1"}, "sdk": {"key": "2"}}}}
            with patch.multiple(ci_graph, declarations=lambda *_: {}, local_files=list, git=lambda *_: "commit"):
                ci_graph.require_current(gihon, products.Context(), ["sdk"], build)
        check(wasm="1", sdk="2")
        for current, changed in ((dict(wasm="3", sdk="4"), "sdk, wasm"), (dict(sdk="2"), "wasm")):
            with self.subTest(current=current), self.assertRaisesRegex(ValueError, f"run: {changed}"):
                check(**current)


class Declarations(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.files = ci_graph.tracked_files()
        cls.products = ci_graph.declarations(files=cls.files)

    def test_every_check_depends_on_its_script_and_the_ci_definition(self):
        for name in ci.REUSABLE:
            inputs = self.products[name]["generated"]
            script = next(word for word in self.products[name]["command"][2:] if word.endswith(".sh"))
            with self.subTest(name=name):
                self.assertLessEqual({script, "scripts/ci-check.sh", "scripts/products.py", ".github/workflows/ci.yml",
                                      "Cargo.lock"}, set(inputs))

    def test_inputs_separate_the_contract_groups_and_the_vt_build(self):
        def inputs(name):
            return set(self.products[name]["generated"])
        self.assertIn("crates/remote/src/lib.rs", inputs("remote") - inputs("core") - inputs("gpu"))
        self.assertIn("src/lib.rs", inputs("core") & inputs("gpu") & inputs("clients"))
        # The VT key leaves out the crate version, so its manifest must not be a file input.
        self.assertNotIn("crates/native/libghostty-vt-sys/Cargo.toml", inputs("vt"))

    def test_one_plan_declares_every_selectable_product(self):
        selectable = ci.required(ci.ROUTINE | {"platforms", "archives"}, intel=True) | ci.native_platforms.CHECKS.keys()
        self.assertLessEqual(selectable | {"vt", "gpu_dx12", "gpu_hardware_metal"}, self.products.keys())
        for name, product in self.products.items():
            with self.subTest(name=name):
                # Gihon passes a dependency as GIHON_DEP_NAME, and Actions outputs use the same names.
                self.assertRegex(name, r"\A[a-z0-9_]+\Z")
                self.assertLessEqual(set(product.get("dependencies", ())), self.products.keys())
                self.assertTrue(product["requires"])

    def test_every_host_computes_the_same_declarations(self):
        # A job on macOS, ARM or Windows validates the plan of the Linux job.
        for system, machine in (("Darwin", "arm64"), ("Windows", "AMD64"), ("Linux", "aarch64")):
            with self.subTest(system=system), patch("platform.system", return_value=system), \
                    patch("platform.machine", return_value=machine):
                self.assertEqual(ci_graph.declarations(files=self.files), self.products)
        self.assertNotIn(str(ci_graph.ROOT), json.dumps(self.products))

    def test_release_baselines_change_the_sdk_receipt(self):
        def verification(mode, **inputs):
            return ci.graph_context("workflow_dispatch", {"inputs": {"mode": mode, **inputs}})
        records = [verification("linux"), verification("full"), verification("release", native_baseline_first_sha256="a"),
                   verification("release", native_baseline_first_sha256="b"), verification("release", native_bootstrap=True)]
        self.assertEqual(len(set(records)), len(records))


class PreparedProgram(unittest.TestCase):
    """Hosted jobs restore the program from a cache, so its record and bytes must prove the pinned source."""

    def prepare(self, content=b"program", **changes):
        """Return the prepared record. Fail if the restored files cannot be used without a download."""
        with tempfile.TemporaryDirectory() as temporary:
            prepared = Path(temporary, "version", "checksum")
            prepared.mkdir(parents=True)
            (prepared / "gihon").write_bytes(content)
            record = gihon.PREPARED_IDENTITY | {"sha256": hashlib.sha256(b"program").hexdigest()} | changes
            (prepared / "trust.json").write_text(json.dumps(record))
            with patch.object(gihon, "PREPARED", prepared), \
                    patch.object(gihon.subprocess, "run", side_effect=AssertionError("started a build tool")), \
                    patch.object(gihon.urllib.request, "urlopen", side_effect=ConnectionError("download")):
                return gihon.prepare_crate()

    def test_valid_program_needs_no_network_or_build_tool(self):
        self.assertEqual(self.prepare()["sha256"], hashlib.sha256(b"program").hexdigest())

    def test_other_source_build_or_bytes_are_prepared_again(self):
        for changes in (dict(content=b"changed"), dict(sha256="0" * 64), dict(sha256=None), dict(crate_version="0.0.9"),
                        dict(crate_sha256="0" * 64), dict(rust_version="1.0.0"), dict(static=False), dict(schema=1)):
            with self.subTest(changes=changes), self.assertRaisesRegex(ConnectionError, "download"):
                self.prepare(**changes)


class Scope(unittest.TestCase):
    def test_only_the_own_branch_or_pr_can_write_a_record(self):
        def scope(event="push", ref="refs/heads/main", head="org/repo", fork=False):
            return ci.record_scope(event, {"repository": {"fork": fork}, "pull_request": {
                "head": {"repo": head and {"full_name": head}}}}, "org/repo", ref)
        self.assertEqual((scope(), scope(event="workflow_dispatch")), ("main", "main"))
        self.assertEqual((scope(ref="refs/heads/topic"), scope(fork=True)), ("", ""))
        merge = "refs/pull/9/merge"
        self.assertEqual(scope("pull_request", merge), "pr")
        self.assertEqual((scope("pull_request", merge, "fork/repo"), scope("pull_request", merge, None)), ("", ""))


if __name__ == "__main__":
    unittest.main()
