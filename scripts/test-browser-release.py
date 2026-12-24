#!/usr/bin/env python3
"""Fast browser artifact, isolation and identity contracts. No compilation or network."""

import contextlib
import io
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch
from types import SimpleNamespace

import browser_gihon
import browser_inputs
import browser_package
import browser_release_checks
import browser_stages
import ci_graph
from products import Context

ROOT = Path(__file__).resolve().parents[1]


class BrowserReleaseContracts(unittest.TestCase):
    def test_plan_needs_no_host_toolchain_or_source_checkout(self):
        options = SimpleNamespace(gihon_plan=True)
        with patch.object(browser_stages, "preflight", side_effect=AssertionError("plan probed a toolchain")), \
                patch.object(browser_gihon, "source_state", side_effect=AssertionError("plan queried Git")), \
                patch.object(browser_gihon, "execute", return_value={"planned": True}):
            self.assertEqual(browser_gihon.package(Path("/not-created"), None, options), {"planned": True})

    def test_compile_identity_excludes_packaging_and_generated_checkout_bindings(self):
        names = ci_graph.local_files()
        declarations = browser_gihon.declarations(names, Context())
        for product in ("wasm_base", "wasm_webgpu", "host_binaries"):
            with self.subTest(product=product):
                declaration = declarations["browser_" + product]
                selected = declaration["generated"]
                self.assertIn("scripts/browser_compile.py", selected)
                self.assertNotIn("scripts/browser_stages.py", selected)
                self.assertNotIn("scripts/browser_package.py", selected)
                self.assertNotIn("crates/wasm/package.json", selected)
                self.assertFalse(any(name.startswith(".github/") for name in selected))
                self.assertFalse(any("/example/pkg/" in name or "/example/pkg-webgpu/" in name for name in selected))
        self.assertEqual(declarations["browser_wasm_base"]["dependencies"], [])
        self.assertEqual(declarations["browser_wasm_webgpu"]["dependencies"], [])
        self.assertEqual(declarations["browser_host_binaries"]["dependencies"], ["browser_wasm_base"])
        base = set(declarations["browser_wasm_base"]["generated"])
        webgpu = set(declarations["browser_wasm_webgpu"]["generated"])
        self.assertIn("crates/wasm/src/replay.rs", base - webgpu)
        self.assertIn("crates/wasm/src/gpu.rs", webgpu - base)

    def test_identity_probe_never_prepares_or_fetches_dependencies(self):
        with patch.object(browser_inputs, "settings", return_value={}) as settings, \
                patch.object(browser_inputs, "probe_output", side_effect=AssertionError("probe ran a command")), \
                patch.object(browser_inputs.subprocess, "run", side_effect=AssertionError("probe ran a command")), \
                contextlib.redirect_stdout(io.StringIO()):
            browser_inputs.probe("wasm_base")
        self.assertEqual(settings.call_args.args[1]["CARGO_NET_OFFLINE"], "true")

    def test_preparation_uses_locked_target_scoped_manifests(self):
        with patch.object(browser_inputs.subprocess, "run") as run:
            browser_inputs.prepare(("wasm", "host", "wasm"))
        self.assertEqual(run.call_count, 2)
        for call, target in zip(run.call_args_list, (browser_inputs.WASM_TARGET, browser_inputs.HOST_TARGET)):
            command = call.args[0]
            self.assertEqual(command[:3], ["cargo", "fetch", "--locked"])
            self.assertEqual(command[command.index("--target") + 1], target)
            self.assertEqual(call.kwargs["env"]["CARGO_NET_OFFLINE"], "false")

    def test_archives_do_not_probe_compiler_or_cargo_configuration(self):
        with patch.object(browser_inputs, "probe_output", side_effect=AssertionError("unexpected compiler probe")), \
                patch.object(browser_inputs, "configuration_digest", side_effect=AssertionError("unexpected Cargo probe")), \
                patch.object(browser_inputs, "source_dirty", return_value=False):
            result = browser_inputs.settings("archives", {}, ROOT, ROOT / "target/test-browser-trees")
        self.assertNotIn("toolchain", result)
        self.assertNotIn("cargo_configuration", result)

    def test_npm_internal_metadata_cannot_enter_public_package(self):
        package = json.loads((ROOT / "crates/wasm/package.json").read_text())
        package["_from"] = "/private/build/terminal-engine.tgz"
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            (directory / "package.json").write_text(json.dumps(package))
            with patch.object(browser_package, "BROWSER", directory):
                with self.assertRaisesRegex(ValueError, "npm internal metadata"):
                    browser_package.validate()

    def test_consumer_contract_imports_unpacked_bytes_not_checkout_files(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / "source/crates/wasm"
            (source / "checks").mkdir(parents=True)
            (source / "example").mkdir()
            (source / "example/client.js").write_text("export const release = 'checkout';\n")
            (source / "checks/consumer.mjs").write_text(
                "import { release } from '../example/client.js';\n"
                "if (release !== 'archive') throw new Error('used checkout bytes');\n")
            package = root / "package"
            (package / "example").mkdir(parents=True)
            (package / "package.json").write_text('{"type":"module"}\n')
            (package / "example/client.js").write_text("export const release = 'archive';\n")
            archive = root / "sdk.tgz"
            with tarfile.open(archive, "w:gz") as packed:
                packed.add(package, arcname="package")
            with patch.object(browser_release_checks, "ROOT", root / "source"), \
                    patch.object(browser_release_checks, "SDK_CHECKS", ("consumer.mjs",)):
                browser_release_checks.check_sdk(archive)
            self.assertEqual((source / "example/client.js").read_text(), "export const release = 'checkout';\n")
            # A missing published import must fail even when the checkout has that file.
            (package / "example/client.js").unlink()
            with tarfile.open(archive, "w:gz") as packed:
                packed.add(package, arcname="package")
            run = subprocess.run
            with patch.object(browser_release_checks, "ROOT", root / "source"), \
                    patch.object(browser_release_checks, "SDK_CHECKS", ("consumer.mjs",)), \
                    patch.object(browser_release_checks.subprocess, "run",
                                 side_effect=lambda *args, **kwargs: run(*args, **kwargs, stderr=subprocess.PIPE)):
                with self.assertRaises(subprocess.CalledProcessError):
                    browser_release_checks.check_sdk(archive)


if __name__ == "__main__":
    unittest.main()
