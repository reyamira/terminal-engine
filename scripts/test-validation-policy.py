"""Fast scope, worker and trust contracts. No producers, network or build tools."""

import contextlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, patch

import ci
import ci_graph
import ci_preflight
import hosted_release
import native_platforms
import validation_policy as policy


def dispatch(**inputs):
    return {"inputs": inputs, "ref": "refs/heads/main",
            "repository": {"full_name": "reyamira/terminal-engine", "fork": False}}


class Scopes(unittest.TestCase):
    def test_all_native_scopes_preserve_their_targets(self):
        for scope in policy.NATIVE_SCOPES:
            for intel in (False, True):
                with self.subTest(scope=scope, intel=intel):
                    checks, routing = policy.manual(dispatch(mode="native", native_scope=scope, intel_macos=intel))
                    expected = native_platforms.checks(scope, intel)
                    if scope in native_platforms.GATE:
                        expected.add("clients")
                    self.assertEqual(checks, expected)
                    self.assertEqual(routing["native_scope"], scope)
                    self.assertLessEqual(checks - {"clients"}, ci.required(checks))

    def test_gpu_environments_do_not_replace_one_another(self):
        cases = (({"gpu_scope": "linux"}, {"source", "gpu"}),
                 ({"gpu_scope": "dx12"}, {"gpu_dx12"}),
                 ({}, {"source", "gpu", "gpu_metal"}),
                 ({"windows": True, "hardware": True},
                  {"source", "gpu", "gpu_metal", "gpu_dx12", "gpu_hardware_metal"}))
        for inputs, expected in cases:
            with self.subTest(inputs=inputs):
                self.assertEqual(policy.manual(dispatch(mode="gpu", **inputs))[0], expected)
                self.assertLessEqual(expected, ci.required(expected))

    def test_browser_host_and_wasm_use_different_dependencies(self):
        self.assertEqual(policy.manual(dispatch(mode="browser", scope="host"))[0], {"host"})
        self.assertEqual(policy.manual(dispatch(mode="browser", scope="wasm"))[0], {"wasm"})
        self.assertIn("vt_example", ci.required({"host"}))
        self.assertNotIn("vt_example", ci.required({"wasm"}))

    def test_unsupported_and_conflicting_inputs_fail_before_workers(self):
        invalid = ({"mode": "prebuild-vt"}, {"mode": "prebuild-browser"}, {"mode": "typo"},
                   {"mode": "native", "native_scope": "typo"},
                   {"mode": "native", "native_scope": "node-platforms", "apple_runner": "namespace-6x14"},
                   {"mode": "gpu", "gpu_scope": "dx12", "hardware": True},
                   {"mode": "gpu", "gpu_scope": "linux", "windows": True},
                   {"mode": "browser", "scope": "typo"}, {"mode": "browser", "glibc": "$(id)"},
                   {"mode": "behavior", "groups": "core,typo"}, {"mode": "full", "hardware": True})
        for inputs in invalid:
            with self.subTest(inputs=inputs), self.assertRaises(ValueError):
                policy.manual(dispatch(**inputs))

    def test_hardware_and_pinned_source_require_the_trusted_dispatch(self):
        for inputs in ({"mode": "gpu", "hardware": True},
                       {"mode": "native", "native_scope": "platforms", "release_sha": "a" * 40}):
            self.assertIsInstance(policy.manual(dispatch(**inputs)), tuple)
            for field, value in (("ref", "refs/heads/topic"),
                                 ("repository", {"full_name": "fork/repo", "fork": True}),
                                 ("repository", {"full_name": "fork/repo", "fork": False})):
                payload = dispatch(**inputs) | {field: value}
                with self.subTest(inputs=inputs, field=field, value=value), self.assertRaises(ValueError):
                    policy.manual(payload)
        with self.assertRaises(ValueError):
            policy.manual(dispatch(mode="native", release_sha="HEAD"))

    def test_pinned_apple_is_not_current_tip_graph_coverage(self):
        checks, routing = policy.manual(dispatch(mode="native", native_scope="full", release_sha="a" * 40))
        self.assertEqual(checks, set())
        self.assertTrue(routing["native_pinned"])
        self.assertEqual(ci.required(checks), set())

    def test_native_matrices_allocate_only_requested_workers(self):
        names = {"native_macos_arm64", "native_musl_x64", "node_musl_arm64"}
        matrices = policy.native_matrices(names, "namespace-12x28")
        self.assertEqual(matrices["native_matrix"]["include"][0]["runner"], "nscloud-macos-sequoia-arm64-12x28")
        self.assertEqual(matrices["node_matrix"]["include"][0]["check"], "node_musl_arm64")
        self.assertEqual(len(matrices["native_matrix"]["include"]), 1)


class WarmEvidence(unittest.TestCase):
    """Platform and release evidence require the jobs themselves, so warm receipts must not skip them."""

    PRODUCTS = {"native-linux-arm64": {"native_linux_arm64"}, "native-macos-arm64": {"native_macos_arm64"},
                "native-linux-musl-x64": {"native_musl_x64"}, "native-macos-x64": {"native_macos_x64"},
                "gpu-metal": {"gpu_metal"}, "contracts": {"core", "remote", "bindings", "operations"},
                "native-linux-x64": {"clients"}, "source": {"source"}, "gpu-vulkan": {"gpu"}}

    def warm_run(self, **inputs):
        """Select a dispatch, then schedule it when a main record can replace every product."""
        with tempfile.TemporaryDirectory() as temporary:
            work = Path(temporary)
            (work / "event.json").write_text(json.dumps(dispatch(**inputs)))
            environment = {"GITHUB_EVENT_NAME": "workflow_dispatch", "GITHUB_REPOSITORY": "reyamira/terminal-engine",
                           "GITHUB_EVENT_PATH": str(work / "event.json"), "GITHUB_REF": "refs/heads/main",
                           "GITHUB_RUN_ATTEMPT": "1"}
            with patch.dict(os.environ, environment), \
                    patch.multiple(ci, SELECTION=work / "selection.json", outputs=Mock(), summarize=Mock()):
                ci.select()
            selection = json.loads((work / "selection.json").read_text())
            declared = {name: {} for name in (*selection["wanted"], "vt")}
            gihon = Mock(work=work)
            gihon.schedule.return_value = {"digest": "plan"}
            with patch.multiple(ci_graph, PLAN=work / "plan", declarations=lambda *_: declared,
                                session=lambda: contextlib.nullcontext(gihon),
                                read_records=lambda *_: [ci_graph.Record("main", "a", frozenset(declared))],
                                bundle=lambda *_: "export"):
                return set(ci_graph.schedule(selection, {})["run"])

    def test_evidence_dispatches_execute_their_required_workers_with_a_reused_vt(self):
        for mode, workers in (("release", hosted_release.RELEASE_JOBS), ("full", hosted_release.PLATFORM_JOBS),
                              ("platform", hosted_release.PLATFORM_JOBS)):
            with self.subTest(mode=mode):
                run = self.warm_run(mode=mode, intel_macos=True)
                for (worker,) in (*workers, *hosted_release.OPTIONAL_PLATFORM_JOBS):
                    if worker != "preflight":  # The plan job itself is this worker.
                        self.assertLessEqual(self.PRODUCTS[worker], run, worker)
                self.assertNotIn("vt", run)

    def test_other_dispatches_keep_reusing_receipts(self):
        for inputs in ({"mode": "linux"}, {"mode": "gpu"}, {"mode": "native", "native_scope": "platforms"}):
            with self.subTest(inputs=inputs):
                self.assertEqual(self.warm_run(**inputs), set())


class Allocation(unittest.TestCase):
    def test_worker_requirements_follow_transitive_declarations(self):
        declarations = {"consumer": {"dependencies": ["middle"], "requires": ["macos-arm64"]},
                        "middle": {"dependencies": ["leaf"], "requires": ["linux-x64"]},
                        "leaf": {"requires": ["zig", "linux-x64"]}, "unrelated": {"requires": ["windows-x64"]}}
        workers = policy.worker_plan(["consumer"], declarations)
        allocated = {name: worker["capabilities"] for worker in workers for name in worker["products"]}
        self.assertEqual(allocated, {"consumer": ["macos-arm64"], "middle": ["linux-x64"],
                                     "leaf": ["linux-x64", "zig"]})
        with self.assertRaises(ValueError):
            policy.worker_plan(["unknown"], declarations)

    def test_docs_need_no_bootstrap_and_policy_changes_require_actionlint(self):
        self.assertEqual(ci.required(ci.affected(["README.md", "docs/guide.md"])), set())
        for path in (".github/workflows/ci.yml", "scripts/ci.py", "scripts/validation_policy.py", "scripts/products.py"):
            with self.subTest(path=path):
                checks, _ = ci.plan("pull_request", {"pull_request": {"base": {"sha": "base"}}}, paths=[path])
                self.assertLessEqual({"preflight_workflows", "preflight_policy"}, ci.required(checks))
        self.assertNotIn("preflight_workflows", ci_preflight.selection({"core"}))

    def test_graph_preflights_rerun_when_a_file_appears_or_disappears(self):
        # The suites fail if a declared source is missing, although they never read its content.
        files = ["LICENSE-APACHE", "scripts/test-ci.py"]
        for name in ("preflight_planning", "preflight_release"):
            with self.subTest(name=name):
                self.assertNotEqual(ci_preflight.declarations(files, None)[name],
                                    ci_preflight.declarations(files[1:], None)[name])

    def test_wrapper_changes_only_select_their_language_but_shared_abi_selects_all(self):
        self.assertEqual(ci.graph_context("pull_request", {}, ["crates/bindings/python/runtime.py"]).clients, "python")
        self.assertEqual(ci.graph_context("pull_request", {}, ["crates/bindings/go/main.go", "crates/bindings/swift/a.swift"]).clients,
                         "go,swift")
        self.assertEqual(ci.graph_context("pull_request", {}, ["crates/bindings/python/runtime.py", "crates/c/ffi.rs"]).clients,
                         "all")
        self.assertTrue(ci.graph_context("pull_request", {}, ["crates/bindings/src/lib.rs"]).stress)
        self.assertFalse(ci.graph_context("pull_request", {}, ["crates/bindings/python/runtime.py"]).stress)
        self.assertTrue(ci.graph_context("workflow_dispatch", dispatch(mode="release")).stress)
        # The graph requests the full SDK gate for this policy.
        for scope in ("full-clients", "full"):
            self.assertEqual(ci.graph_context("workflow_dispatch", dispatch(mode="native", native_scope=scope)).policy,
                             "full")

    def test_only_a_verified_integrated_push_skips_replay(self):
        push = dispatch() | {"before": "a" * 40, "after": "b" * 40}
        for verified, expected in ((True, set()), (False, {"source", "core", "preflight"})):
            with self.subTest(verified=verified), \
                    patch("integration_proof.verified_integration", return_value=verified), \
                    patch.object(ci, "vt_changed", return_value=False):
                checks, _ = ci.plan("push", push, paths=["tests/engine.rs"])
            self.assertEqual(checks, expected - {"preflight"})
        with patch("integration_proof.verified_integration", return_value=True), \
                patch.object(ci, "vt_changed", return_value=True):
            self.assertEqual(ci.plan("push", push, paths=["Cargo.lock"])[0], {"vt"})

    def test_missing_base_fetch_is_bounded_and_uses_only_a_full_object_name(self):
        failure = subprocess.CalledProcessError(128, "git diff")
        with patch.object(ci, "git", side_effect=[failure, b"docs/guide.md\0"]), \
                patch.object(ci.subprocess, "run") as fetch:
            self.assertEqual(ci.changed_paths("a" * 40), ["docs/guide.md"])
        self.assertEqual(fetch.call_args.kwargs["timeout"], 30)
        self.assertEqual(fetch.call_args.args[0], ["git", "fetch", "--no-tags", "--depth=1", "origin", "a" * 40])
        with patch.object(ci, "git", side_effect=failure), patch.object(ci.subprocess, "run") as fetch:
            self.assertIsNone(ci.changed_paths("--upload-pack=bad"))
        fetch.assert_not_called()

    def test_merge_group_diff_starts_at_the_complete_group_base(self):
        with patch.object(ci, "changed_paths", return_value=["crates/c/ffi.rs", "crates/wasm/src/lib.rs"]) as changed:
            checks, _ = ci.plan("merge_group", {"merge_group": {"base_sha": "a" * 40}})
        changed.assert_called_once_with("a" * 40)
        self.assertLessEqual({"clients", "source", "browser", "wasm"}, checks)


if __name__ == "__main__":
    unittest.main()
