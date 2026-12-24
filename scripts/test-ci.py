"""Check that CI skips work only for changes and receipts that justify it."""

import hashlib
import json
import os
from pathlib import Path
import posixpath
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

import build_identity
import cargo_inputs
import ci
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
            ("scripts/npm_release.py", {"release"}),
            (".github/workflows/publish-npm.yml", {"release"}),
            ("scripts/local-native.sh", {"release"}),
            ("scripts/local-browser.sh", {"release"}),
            ("scripts/browser_gihon.py", {"release"}),
            ("scripts/browser_inputs.py", {"release"}),
            ("scripts/browser_stages.py", {"browser", "release"}),
            ("scripts/gihon.py", ci.ROUTINE),
            ("scripts/install_zig.py", ci.ROUTINE),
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
            ("scripts/behavior-producer.sh", ci.CONTRACTS | {"source"}),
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

    def test_merge_requires_every_check_that_its_pr_required(self):
        # A merge once dropped checks that its PR had passed, so the fan-in on main never required their receipts.
        for paths, expected in ((["src/lib.rs"], ci.CONTRACTS | ci.BROWSER_SCOPES | {"gpu", "source"}),
                                (["crates/wasm/package.json", "crates/c/ffi.rs"], {"browser", "clients", "source"}),
                                (["scripts/browser_gihon.py", "scripts/local-native.sh"], {"release"}),
                                (["README.md"], set())):
            diff = b"".join(path.encode() + b"\0" for path in paths)
            for event, payload in (("pull_request", {"pull_request": {"base": {"sha": "base"}}}),
                                   ("push", {"before": "base"})):
                with self.subTest(paths=paths, event=event), patch.object(ci, "git", return_value=diff):
                    self.assertEqual(ci.plan(event, payload)[0], expected)

    def test_large_pr_and_moved_file(self):
        paths = [f"docs/{i}.md" for i in range(350)] + ["crates/c/old.rs", "crates/remote/new.rs"]
        self.assertEqual(ci.affected(paths), {"source", "clients", "remote", "bindings", "host"})

    def test_missing_diff_base_runs_all_linux_checks(self):
        with patch.object(ci, "git", side_effect=subprocess.CalledProcessError(128, "git diff")):
            checks, _ = ci.plan("pull_request", {"pull_request": {"base": {"sha": "missing"}}})
        self.assertEqual(checks, ci.ROUTINE)

    def test_manual_validation_selects_its_whole_mode(self):
        full = ci.ROUTINE | {"platforms"}
        # A release builds and checks the browser archives instead of the browser checks.
        for payload, expected in (({}, full), ({"inputs": {"mode": "full"}}, full), ({"inputs": {"mode": "linux"}}, ci.ROUTINE),
                                  ({"inputs": {"mode": "release"}},
                                   full - {"browser", "host", "wasm"} | {"archives"})):
            with self.subTest(payload=payload):
                self.assertEqual(ci.plan("workflow_dispatch", payload)[0], expected)

    def test_privileged_modes_only_on_upstream_main(self):
        # The platform companion must never repeat a Linux x64 build.
        for mode, expected in (("prebuild-vt", {"vt"}), ("platform", {"platforms", "privacy", "release"}),
                               ("prebuild-browser", {"browser", "host", "wasm"})):
            for ref, fork in (("refs/heads/main", False), ("refs/heads/main", True), ("refs/heads/topic", False)):
                event = {"inputs": {"mode": mode}, "ref": ref, "repository": {"fork": fork}}
                with self.subTest(mode=mode, ref=ref, fork=fork):
                    if fork or ref != "refs/heads/main":
                        with self.assertRaises(ValueError):
                            ci.plan("workflow_dispatch", event)
                    else:
                        self.assertEqual(ci.plan("workflow_dispatch", event)[0], expected)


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
                # The browser host links the shared VT build. The WASM modules compile their own.
                ({"host"}, {planning, "host", "vt_example"}),
                ({"wasm"}, {planning, "wasm"}),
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
                self.assertEqual(len(started(product)), 1)

    def test_results_of_matrix_jobs_and_called_workflows_count(self):
        a, b, c = ({"artifact": name} for name in "abc")
        needs = {"plan": {"outputs": {"request": "{}", "result": json.dumps(a)}}, "skipped": {"outputs": {}},
                 "matrix": {"outputs": {"result_linux": json.dumps(b), "result_macos": ""}},
                 "called": {"outputs": {"results": json.dumps([None, c]), "package_id": "7"}}}
        self.assertEqual(ci.job_results(needs), [a, b, c])


class RecordTrust(unittest.TestCase):
    def test_only_a_pr_of_this_repository_reads_a_pr_record(self):
        records = {"RECORD_MAIN": "gihon-ci-main-1", "RECORD_PR": "gihon-ci-pr-2"}
        for scope, expected in (("main", ""), ("", ""), ("pr", "gihon-ci-pr-2")):
            with self.subTest(scope=scope), tempfile.TemporaryDirectory() as temporary:
                selection = Path(temporary, "selection.json")
                selection.write_text(json.dumps({"scope": scope}))
                with patch.multiple(ci, SELECTION=selection, outputs=Mock(), summarize=Mock()), \
                        patch.dict(ci.os.environ, records), \
                        patch.object(ci, "pin", return_value={"run": [], "wanted": []}) as pin:
                    ci.schedule()
                self.assertEqual(pin.call_args.args[1], {"main": "gihon-ci-main-1", "pr": expected})

    def test_an_incompatible_request_never_opens_a_build_session(self):
        with patch.object(ci_graph, "session", side_effect=AssertionError("started incompatible graph")):
            with self.assertRaisesRegex(ValueError, "pinned public bootstrap"):
                ci_graph.run(["vt"], "vt", {"bootstrap": {**gihon.BOOTSTRAP_IDENTITY, "crate_sha256": "0" * 64}})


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
            with patch.multiple(ci_graph, local_declarations=lambda *_: {}, source_commit=lambda: "commit"):
                ci_graph.require_current(gihon, products.Context(), ["sdk"], build)
        check(wasm="1", sdk="2")
        for current, changed in ((dict(wasm="3", sdk="4"), "sdk, wasm"), (dict(sdk="2"), "wasm")):
            with self.subTest(current=current), self.assertRaisesRegex(ValueError, f"run: {changed}"):
                check(**current)


    def test_source_archive_never_invents_a_commit(self):
        declared = {"consumer": {}, "host": {"commit_bound": True}, "archives": {"dependencies": ["host"]},
                    "bundle": {"dependencies": ["archives"]}}
        with patch.multiple(ci_graph, is_checkout=lambda: False, declarations=lambda *_: declared, local_files=list,
                            git=Mock(side_effect=AssertionError("asked Git about another repository"))):
            self.assertIsNone(ci_graph.source_commit())
            self.assertEqual(ci_graph.local_declarations(products.Context(), ["consumer"]), {"consumer": {}})
            with self.assertRaisesRegex(ValueError, "Git checkout: bundle"):
                ci_graph.local_declarations(products.Context(), ["bundle"])


class CargoTargets(unittest.TestCase):
    """An isolated tree gets an empty file for each Cargo target whose source is not an input."""

    def empty(self, target, *files):
        with tempfile.TemporaryDirectory() as temporary:
            manifest = Path(temporary, "fixtures/new/Cargo.toml")
            manifest.parent.mkdir(parents=True)
            manifest.write_text(f'[package]\nname = "new"\n[[bin]]\nname = "new"\npath = "{target}"\n')
            return cargo_inputs.empty_files(temporary, ["fixtures/new/Cargo.toml", *files])

    def test_target_beside_its_package_is_one_normal_path(self):
        self.assertEqual(self.empty("../old/main.rs"), ("fixtures/old/main.rs",))
        self.assertEqual(self.empty("../old/main.rs", "fixtures/old/main.rs"), ())

    def test_target_outside_the_source_root_is_refused(self):
        for target in ("../../../main.rs", "/main.rs"):
            with self.subTest(target=target), self.assertRaisesRegex(ValueError, "leaves the source root"):
                self.empty(target)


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
                # Gihon refuses the whole plan if one path of any product is not normal.
                for path in (*product["generated"], *product.get("empty_files", ())):
                    self.assertEqual(path, posixpath.normpath(path))
                    self.assertFalse(path.startswith(("../", "/")), path)

    def test_every_linux_check_identifies_its_build(self):
        for name in (ci.REUSABLE - {"clients"}) | {"vt", "vt_example"}:
            with self.subTest(name=name):
                self.assertLessEqual({"settings", "cargo", "cc", "ld"}, set(self.products[name]["tools"]["build"]))
        # The SDK gate probes its own tools, so no other run can use its receipt.
        self.assertEqual(self.products["clients"]["environment"], [ci_graph.RUN])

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


class BuildIdentity(unittest.TestCase):
    """Local receipts depend on the programs and settings that a build really uses."""

    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name)
        for name in ("cc", "wrapper", "other"):
            self.program(name, name)

    def program(self, name, version):
        path = self.directory / name
        path.write_text(f"#!/bin/sh\necho {version}\n")
        path.chmod(0o755)
        return str(path)

    def identity(self, part, **environment):
        with patch.dict(build_identity.os.environ, {"PATH": f"{self.directory}:/usr/bin:/bin", **environment}, clear=True):
            return build_identity.identify(part)

    def test_every_way_to_select_a_compiler_changes_the_identity(self):
        other, plain = str(self.directory / "other"), self.identity("cc")
        for name in ("CC", "HOST_CC", "TARGET_CC", "CC_x86_64-unknown-linux-gnu", "CC_x86_64_unknown_linux_gnu"):
            with self.subTest(name=name):
                self.assertNotEqual(self.identity("cc", **{name: other}), plain)
        for name in ("CXX", "CC_ENABLE_DEBUG_OUTPUT"):
            with self.subTest(name=name):
                self.assertEqual(self.identity("cc", **{name: other}), plain)

    def test_replaced_program_at_the_same_path_changes_the_identity(self):
        # A wrapper keeps its own bytes and here also its output, so only the second word shows the change.
        for command in ("other", "wrapper other"):
            self.program("other", "other")
            before = self.identity("cc", CC=command)
            self.program("other", "updated")
            with self.subTest(command=command):
                self.assertNotEqual(self.identity("cc", CC=command), before)

    def test_program_path_with_a_space_is_not_split(self):
        self.program("my compiler", "one")
        path = str(self.directory / "my compiler")
        for value in (path, f"'{path}' -m64"):
            self.program("my compiler", "one")
            before = self.identity("cc", CC=value)
            self.program("my compiler", "two")
            with self.subTest(value=value):
                self.assertNotEqual(self.identity("cc", CC=value), before)

    def test_missing_selected_program_fails(self):
        with self.assertRaises(ValueError):
            self.identity("cc", CC="absent")

    def test_a_broken_required_tool_fails_before_a_build_can_start(self):
        (self.directory / "cc").write_text("#!/bin/sh\nexit 1\n")
        with self.assertRaisesRegex(ValueError, "version probe"):
            self.identity("cc")

    def test_an_override_without_the_default_version_flag_keeps_its_identity(self):
        (self.directory / "other").write_text("#!/bin/sh\nexit 2\n")
        self.assertEqual(self.identity("cc", CC="other")["CC"]["status"], 2)

    def test_missing_target_libraries_fail_without_installing_them(self):
        target = self.directory / "rustlib"
        target.mkdir()
        with patch.object(build_identity.subprocess, "check_output", return_value=str(target)):
            with self.assertRaisesRegex(ValueError, "standard library"):
                build_identity.standard_library("wasm32-unknown-unknown")
            (target / "libstd-compiler-hash.rlib").touch()
            self.assertEqual(build_identity.standard_library("wasm32-unknown-unknown"), ["libstd-compiler-hash.rlib"])

    def test_optional_tic_is_not_required_but_terminal_test_programs_are(self):
        with patch.object(build_identity.shutil, "which", return_value=None):
            self.assertEqual(build_identity.programs("tic"), {"default": "missing"})
            with self.assertRaisesRegex(ValueError, "terminal test program"):
                build_identity.terminal()

    def test_settings_leave_out_locations_and_values(self):
        plain = self.identity("settings")
        self.assertEqual(self.identity("settings", CARGO_TARGET_DIR="/x", CARGO_HOME="/x", CARGO_TERM_COLOR="always",
                                       GH_TOKEN="secret", EDITOR="vi"), plain)
        for name in ("RUSTFLAGS", "CFLAGS", "CARGO_PROFILE_RELEASE_OPT_LEVEL", "NODE_OPTIONS", "TE_CI_LLD"):
            with self.subTest(name=name):
                changed = self.identity("settings", **{name: "private-value"})
                self.assertNotEqual(changed, plain)
                self.assertNotIn("private-value", json.dumps(changed))

    def configuration(self, text, command="1"):
        """Identify a Cargo configuration of the user, outside the checkout, in one public command."""
        home = self.directory / "home"
        (home / ".cargo").mkdir(parents=True, exist_ok=True)
        (home / ".cargo/config.toml").write_text(text)
        environment = {"HOME": str(home), "PATH": f"{self.directory}:/usr/bin:/bin", "TE_COMMAND_ID": command}
        return cargo_inputs.configuration_digest(environment, self.directory / "root", self.directory / "root")

    def test_program_that_a_cargo_configuration_selects_changes_the_identity(self):
        path = self.directory / "other"
        (self.directory / "home").mkdir()
        for text, changed in (
                (f'[target.x86_64-unknown-linux-gnu]\nlinker = "{path}"', "other"),
                ('[target."cfg(unix)"]\nrunner = "wrapper other"', "other"),
                ('[build]\nrustc-wrapper = "other"', "other"),
                ('[build]\nrustc-workspace-wrapper = "other"', "other"),
                ('[env]\nCC = "wrapper other"', "other"),
                ('[env]\nCC_x86_64-unknown-linux-gnu = { value = "other", force = true }', "other"),
                # Cargo starts a relative path from the directory that holds .cargo.
                ('[target.x86_64-unknown-linux-gnu]\nlinker = "./tool"', "home/tool")):
            self.program(changed, "first")
            before = self.configuration(text)
            self.assertEqual(self.configuration(text), before)
            self.program(changed, "second")
            with self.subTest(text=text):
                self.assertNotEqual(self.configuration(text), before)

    def test_only_the_same_command_reuses_results_with_unidentified_content(self):
        opaque = ({"RUSTFLAGS": "-C link-arg=/x/libcustom.a"}, {"RUSTFLAGS": "--extern name=file"},
                  {"CARGO_ENCODED_RUSTFLAGS": "-C\x1flinker=/x/ld"}, {"RUSTFLAGS": "-C profile-use=default"},
                  {"CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS": "-lcustom"}, {"RUSTFLAGS": "@flags"},
                  {"CFLAGS": "-W -lcustom"}, {"CFLAGS": "-W object"}, {"CXXFLAGS_x86_64-unknown-linux-gnu": "-fplugin=name"},
                  {"CFLAGS": "-O2 -Wl,-T,script"}, {"LDFLAGS": "-Lx"}, {"CC": "cc -specs=name"}, {"CPATH": "/x"},
                  {"LD_LIBRARY_PATH": "/python/lib", "pythonLocation": "/python"}, {"LD_PRELOAD": "x.so"}, {"NODE_OPTIONS": "--require=x"}, {"CARGO_BUILD_TARGET": "custom.json"})
        plain = ({}, {"RUSTFLAGS": "-C target-cpu=x86-64-v3 -Copt-level=0 -D warnings --cfg tokio_unstable"},
                 {"CFLAGS": "-O2 -g -Wall -Wno-error=format -fPIC -DNAME=1 -march=x86-64-v3"},
                 {"LD_LIBRARY_PATH": "", "PKG_CONFIG_PATH": ""},
                 {"CC": "wrapper other -m64"}, {"CARGO_BUILD_TARGET": "x86_64-unknown-linux-gnu"})
        for environment, reusable in (*((case, False) for case in opaque), *((case, True) for case in plain)):
            environment = {"PATH": f"{self.directory}:/usr/bin:/bin", **environment}
            with self.subTest(environment=environment):
                self.assertEqual(cargo_inputs.opaque_variables(environment) == [], reusable)

        for text in ('[build]\nrustflags = ["-C", "link-arg=/x/libcustom.a"]', '[build]\nrustc = "other"',
                     '[build]\ntarget = "custom.json"', 'include = "more.toml"', '[env]\nPATH = "/x"',
                     '[env]\nCFLAGS = { value = "x.o" }', '[target.x86_64-unknown-linux-gnu]\nrunner = ["other", "-L", "/x"]',
                     '[target.x86_64-unknown-linux-gnu.foo]\nrustc-link-lib = ["foo"]'):
            with self.subTest(text=text):
                self.assertEqual(self.configuration(text), self.configuration(text))
                self.assertNotEqual(self.configuration(text), self.configuration(text, command="2"))
        for text in ('[build]\nrustflags = "-D warnings"\njobs = 2', '[target.unused]\nlinker = "absent"'):
            with self.subTest(text=text):
                self.assertEqual(self.configuration(text), self.configuration(text, command="2"))

    def test_the_caller_cannot_choose_the_command_identity(self):
        def identity():
            code = "import gihon; print(gihon.COMMAND_ID)"
            return subprocess.check_output([sys.executable, "-B", "-c", code], cwd=ci_graph.ROOT / "scripts",
                                           env={**os.environ, "TE_COMMAND_ID": "forced", "GITHUB_RUN_ID": "forced"})

        self.assertNotEqual(identity(), identity())

    def test_probe_output_binds_unidentified_content_to_the_command(self):
        def output(command, **environment):
            return subprocess.check_output(
                [sys.executable, "-B", "scripts/build_identity.py", "settings"], cwd=ci_graph.ROOT,
                env={"PATH": os.environ["PATH"], "HOME": str(self.directory), "TE_COMMAND_ID": command, **environment})

        self.assertEqual(output("1", RUSTFLAGS="-Copt-level=0"), output("2", RUSTFLAGS="-Copt-level=0"))
        self.assertEqual(output("1", RUSTFLAGS="-lcustom"), output("1", RUSTFLAGS="-lcustom"))
        self.assertNotEqual(output("1", RUSTFLAGS="-lcustom"), output("2", RUSTFLAGS="-lcustom"))

    def test_linked_sources_cannot_change_unseen(self):
        tree, outside = self.directory / "tree", self.directory / "outside"
        tree.mkdir(), outside.mkdir()
        (tree / "source").write_text("one")
        (tree / "inside").symlink_to("source")
        before = cargo_inputs.tree_digest(tree)
        (tree / "source").write_text("two")
        self.assertNotEqual(cargo_inputs.tree_digest(tree), before)
        for target in (outside, "absent"):
            (tree / "link").symlink_to(target)
            with self.subTest(target=target), self.assertRaisesRegex(ValueError, "links"):
                cargo_inputs.tree_digest(tree)
            (tree / "link").unlink()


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
                    patch.object(gihon, "crate_source", side_effect=ConnectionError("download")):
                return gihon.prepare_crate()

    def test_valid_program_needs_no_network_or_build_tool(self):
        self.assertEqual(self.prepare()["sha256"], hashlib.sha256(b"program").hexdigest())

    def test_other_source_build_or_bytes_are_prepared_again(self):
        for changes in (dict(content=b"changed"), dict(sha256="0" * 64), dict(sha256=None), dict(crate_version="0.0.9"),
                        dict(crate_sha256="0" * 64), dict(rust_version="1.0.0"), dict(static=False), dict(schema=1),
                        dict(recipe_sha256="0" * 64)):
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
