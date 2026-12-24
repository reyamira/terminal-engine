"""Check coherent receipt reuse, history retention and product declarations without running producers."""

import contextlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

import ci_graph
import gihon_history
import products
import tool_products


class Scheduling(unittest.TestCase):
    def request(self, records, wanted=("check",), **changes):
        declarations = {"vt": {}, "middle": {"dependencies": ["vt"]},
                        "check": {"dependencies": ["middle"]}, "unrelated": {}, "other": {}}
        with tempfile.TemporaryDirectory() as temporary:
            work = Path(temporary)
            gihon = Mock(work=work)
            gihon.schedule.return_value = {"digest": "plan"}
            selection = {"wanted": wanted, "fresh": False, "rebuild": [], "scope": "pr",
                         "context": {}, "image": "image", **changes}
            with patch.multiple(ci_graph, PLAN=work / "plan", declarations=lambda *_: declarations), \
                    patch.object(ci_graph, "session", return_value=contextlib.nullcontext(gihon)), \
                    patch.object(ci_graph, "read_records", return_value=records), \
                    patch.object(ci_graph, "bundle", return_value="export"):
                return ci_graph.schedule(selection, {})

    def test_requested_dependency_coverage_beats_unrelated_receipts(self):
        records = [ci_graph.Record("main", "a", frozenset(("unrelated", "other", "vt"))),
                   ci_graph.Record("pr", "b", frozenset(("vt", "middle")))]
        request = self.request(records)
        self.assertEqual(request["run"], ["check"])
        self.assertEqual(request["base"]["products"], ["middle", "vt"])

    def test_missing_transitive_dependencies_are_scheduled(self):
        request = self.request([])
        self.assertEqual(request["run"], ["check", "middle", "vt"])
        self.assertIsNone(request["base"])

    def test_a_rebuilt_dependency_also_repeats_its_dependents(self):
        proven = [ci_graph.Record("main", "a", frozenset(("vt", "middle", "check")))]
        for changes in ({"rebuild": ["middle"]}, {"fresh": True}):
            with self.subTest(changes):
                request = self.request(proven, **changes)
                self.assertEqual(request["run"], ["check", "middle"])
                self.assertEqual(request["base"]["products"], ["vt"])

    def test_undeclared_product_stops_the_plan(self):
        with self.assertRaisesRegex(ValueError, "unknown"):
            self.request([], wanted=("unknown",))

    def test_publishing_reuses_exact_vt_without_recompiling_it(self):
        request = self.request([ci_graph.Record("main", "a", frozenset(("vt",)))], wanted=("vt",),
                               routing={"publish_vt": True})
        self.assertEqual(request["run"], ["vt"])
        self.assertEqual(request["base"]["products"], ["vt"])

    def test_damaged_record_costs_only_its_reuse(self):
        def receive(pin, _products, _bundle):
            if pin == "a":
                raise ValueError("damaged")
        with tempfile.TemporaryDirectory() as temporary:
            for scope in ("main", "pr"):
                Path(temporary, scope).mkdir()
                Path(temporary, scope, "products.json").write_text('["check"]')
            gihon = Mock()
            gihon.receive.side_effect = receive
            gihon.schedule.return_value = {"reusable": ["check"]}
            with patch.object(ci_graph, "RECORDS", Path(temporary)):
                records = ci_graph.read_records(gihon, {"main": "key-a", "pr": "key-b"}, Path(temporary, "plan.json"))
        self.assertEqual(records, [ci_graph.Record("pr", "b", frozenset(("check",)))])
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary, "history.json")
            for pin in ("a" * 64, "b" * 64, "a" * 64):
                gihon_history.remember(path, pin, ["library"])
            self.assertEqual(gihon_history.pins(path), ["a" * 64, "b" * 64])

    def test_checkpoint_history_includes_reused_products(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "checkpoints").mkdir()
            pin = "a" * 64
            (root / "checkpoints" / f"{pin}.json").write_text(json.dumps({"artifacts": {"library": {}, "check": {}}}))
            log, record = root / "events", root / "history.json"
            log.write_text(json.dumps({"digest": pin, "product": "check"}) + '\n{"incomplete":')
            gihon_history.absorb(log, record, root)
            self.assertEqual(gihon_history.load(record)["builds"][0]["products"], ["check", "library"])
            self.assertFalse(log.exists())


class Declarations(unittest.TestCase):
    def test_no_check_declares_outputs(self):
        # Gihon rejects the whole plan otherwise, and a check output could carry private SDK state to other jobs.
        for name, product in ci_graph.declarations(files=ci_graph.local_files()).items():
            with self.subTest(name):
                self.assertFalse("verify" in product and product.get("outputs"))

    def test_packaging_metadata_does_not_invalidate_compiled_tools(self):
        files = ci_graph.local_files()
        declared = tool_products.declarations(files, products.Context())
        binary = declared["tools_binaries_linux_x64"]
        archive = declared["tools_archive_linux_x64"]
        self.assertNotIn("scripts/package-tools-producer.sh", binary["generated"])
        self.assertNotIn("docs/remote.md", binary["generated"])
        self.assertIn("scripts/package-tools-producer.sh", archive["generated"])
        self.assertEqual(archive["dependencies"], ["tools_binaries_linux_x64"])
        self.assertIn("scripts/tool_compile.py", binary["generated"])


if __name__ == "__main__":
    unittest.main()
