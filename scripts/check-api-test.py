#!/usr/bin/env python3
"""Fast contract checks for API manifest and dependency-boundary reporting."""

import importlib.util
import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
import api_surface

spec = importlib.util.spec_from_file_location("check_api", Path(__file__).with_name("check-api.py"))
check_api = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check_api)


class FeatureContracts(unittest.TestCase):
    def test_breaking_release_boundary_preserves_one_x_minors(self):
        def permits(before, after):
            return check_api.permits_breaking({"version": before}, {"version": after})

        self.assertFalse(permits("1.0.0", "1.1.0"))
        self.assertFalse(permits("1.0.0", "1.0.1"))
        self.assertFalse(permits("0.9.0", "0.9.1"))
        self.assertTrue(permits("0.9.0", "0.10.0"))
        self.assertTrue(permits("0.9.0", "1.0.0"))
        self.assertTrue(permits("1.9.0", "2.0.0"))

    def test_removed_default_dependency_edge_survives_alias_changes(self):
        old = {"features": {"default": ["transport"], "transport": ["dep:io", "io/poll"]}}
        new = {"features": {"default": ["transport"], "transport": ["dep:io"]}}
        self.assertEqual(check_api.manifest_breaks(old, new), ["removed default feature edge: io/poll"])

    def test_alias_cycles_terminate_and_keep_transitive_defaults(self):
        package = {"features": {"default": ["a"], "a": ["b"], "b": ["a", "dep:io"]}}
        self.assertEqual(check_api.default_features(package), ["a", "b", "dep:io"])

    def test_removed_optional_feature_fails_without_default_change(self):
        old = {"features": {"default": [], "render": ["dep:gpu"]}}
        new = {"features": {"default": [], "paint": ["dep:gpu"]}}
        self.assertEqual(check_api.manifest_breaks(old, new), ["removed feature: render"])


class ForeignTypes(unittest.TestCase):
    def test_impl_headers_and_definition_bounds_are_public_dependencies(self):
        def item(kind, data, visibility="public"):
            return {"crate_id": 0, "visibility": visibility, "attrs": [], "inner": {kind: data}}

        foreign = {"resolved_path": {"id": 90}}
        doc = {
            "index": {
                "1": item("struct", {"generics": {"bound": foreign}}),
                "2": item("impl", {"blanket_impl": None, "is_synthetic": False,
                                    "trait": {"id": 91}, "for": {"id": 1}}, "default"),
                "3": item("impl", {"blanket_impl": {"generic": "T"}, "is_synthetic": False,
                                    "trait": {"id": 92}}, "default"),
                # Unreachable enums must not crash inventory generation.
                "4": item("enum", {}),
                "5": {**item("enum", {}), "attrs": ["non_exhaustive"]},
            },
            "paths": {
                "1": {"crate_id": 0, "path": ["local", "Public"]},
                "5": {"crate_id": 0, "path": ["local", "Open"]},
                "90": {"crate_id": 1, "path": ["foreign", "Bound"]},
                "91": {"crate_id": 1, "path": ["foreign", "Trait"]},
                "92": {"crate_id": 2, "path": ["blanket_only", "Trait"]},
            },
            "external_crates": {"1": {"name": "foreign"}, "2": {"name": "blanket_only"}},
        }
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "public.json"
            path.write_text(json.dumps(doc))
            result = api_surface.surface(path)
        self.assertEqual(result["external_types"], {"foreign": ["foreign::Bound", "foreign::Trait"]})
        self.assertEqual(result["enums"], {"local::Open": "open"})


if __name__ == "__main__":
    unittest.main()
