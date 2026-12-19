#!/usr/bin/env python3
"""Fast contract checks for API manifest and dependency-boundary reporting."""

import importlib.util
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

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
        self.assertEqual(check_api.manifest_breaks(old, new), [
            "removed default feature edge: io/poll",
            "removed feature edge: transport -> io/poll",
        ])

    def test_alias_cycles_terminate_and_keep_transitive_defaults(self):
        package = {"features": {"default": ["a"], "a": ["b"], "b": ["a", "dep:io"]}}
        self.assertEqual(check_api.default_features(package), ["a", "b", "dep:io"])

    def test_removed_optional_feature_fails_without_default_change(self):
        old = {"features": {"default": [], "render": ["dep:gpu"]}}
        new = {"features": {"default": [], "paint": ["dep:gpu"]}}
        self.assertEqual(check_api.manifest_breaks(old, new), ["removed feature: render"])

    def test_removed_render_common_edge_breaks_optional_cpu_feature(self):
        old = {"features": {"default": [], "render-cpu": ["render-common"],
                            "render-common": ["dep:fonts"]}}
        new = {"features": {"default": [], "render-cpu": [],
                            "render-common": ["dep:fonts"]}}
        self.assertEqual(check_api.manifest_breaks(old, new), [
            "removed feature edge: render-cpu -> dep:fonts",
            "removed feature edge: render-cpu -> render-common",
        ])

    def test_equivalent_feature_edges_do_not_break(self):
        cases = [
            ({"render": ["common", "dep:gpu"], "common": ["dep:gpu"]},
             {"render": ["common"], "common": ["dep:gpu"]}),
            ({"render": ["dep:gpu"]},
             {"render": ["alias"], "alias": ["dep:gpu"]}),
            ({"render": ["gpu/poll"]},
             {"render": ["dep:gpu", "gpu?/poll"]}),
            ({"render": ["gpu?/poll"]},
             {"render": ["gpu/poll"]}),
            ({"a": ["a", "b"], "b": ["a", "dep:gpu"]},
             {"a": ["b"], "b": ["a", "dep:gpu"]}),
        ]
        for before, after in cases:
            with self.subTest(before=before, after=after):
                self.assertEqual(check_api.manifest_breaks(
                    {"features": before}, {"features": after}), [])

    def test_strong_dependency_edge_preserves_implicit_optional_alias(self):
        dependency = {"name": "graphics", "rename": "gpu", "optional": True,
                      "uses_default_features": False, "features": []}
        old = {"features": {"render": ["gpu", "gpu?/poll"], "gpu": ["dep:gpu"]},
               "dependencies": [dependency]}
        new = {"features": {"render": ["gpu/poll"], "gpu": ["dep:gpu"]},
               "dependencies": [dependency]}
        self.assertEqual(check_api.manifest_breaks(old, new), [])
        self.assertEqual(check_api.manifest_breaks(new, old), [])

    def test_nonoptional_dependency_edge_does_not_enable_same_named_feature(self):
        dependency = {"name": "gpu", "rename": None, "optional": False,
                      "uses_default_features": False, "features": []}
        old = {"features": {"render": ["gpu", "gpu/poll"], "gpu": []},
               "dependencies": [dependency]}
        new = {"features": {"render": ["gpu/poll"], "gpu": []},
               "dependencies": [dependency]}
        self.assertEqual(check_api.manifest_breaks(old, new),
                         ["removed feature edge: render -> gpu"])

    def test_dependency_configuration_and_renames_expand_to_equivalent_edges(self):
        dependency = {"name": "graphics", "rename": "gpu", "optional": True,
                      "uses_default_features": True, "features": ["poll"]}
        old = {"features": {"render": ["dep:gpu"]}, "dependencies": [dependency]}
        new = {"features": {"render": ["gpu/poll", "gpu/default"]},
               "dependencies": [{**dependency, "uses_default_features": False, "features": []}]}
        self.assertEqual(check_api.manifest_breaks(old, new), [])
        self.assertEqual(check_api.manifest_breaks(new, old), [])

    def test_dependency_target_entry_order_does_not_change_expanded_edges(self):
        dependency = {"name": "gpu", "rename": None, "optional": True,
                      "uses_default_features": False, "features": ["poll"]}
        dependencies = [dependency, {**dependency, "features": ["capture"]}]
        old = {"features": {"render": ["dep:gpu"]}, "dependencies": dependencies}
        new = {"features": {"render": ["dep:gpu"]}, "dependencies": dependencies[::-1]}
        self.assertEqual(check_api.manifest_breaks(old, new), [])

    def test_removed_transitive_dependency_feature_reaches_every_selecting_feature(self):
        old = {"features": {"render": ["common"], "common": ["gpu/poll"]}}
        new = {"features": {"render": ["common"], "common": ["dep:gpu"]}}
        self.assertEqual(check_api.manifest_breaks(old, new), [
            "removed feature edge: common -> gpu/poll",
            "removed feature edge: render -> gpu/poll",
        ])

    def test_weak_dependency_edge_does_not_preserve_activation(self):
        old = {"features": {"render": ["gpu/poll"]}}
        new = {"features": {"render": ["gpu?/poll"]}}
        self.assertEqual(check_api.manifest_breaks(old, new), [
            "removed feature edge: render -> dep:gpu",
            "removed feature edge: render -> gpu/poll",
        ])

    def test_cycles_and_unknown_edges_keep_removal_diagnostics(self):
        old = {"features": {"a": ["b"], "b": ["a", "unknown", "gpu?/poll"]}}
        new = {"features": {"a": ["b"], "b": ["a"]}}
        self.assertEqual(check_api.manifest_breaks(old, new), [
            "removed feature edge: a -> gpu?/poll",
            "removed feature edge: a -> unknown",
            "removed feature edge: b -> gpu?/poll",
            "removed feature edge: b -> unknown",
        ])

    def test_release_candidate_versions_follow_numeric_release_boundaries(self):
        cases = [
            ("0.9.0-rc.1", "0.9.0-rc.2", False),
            ("0.9.0-rc.2", "0.9.0", False),
            ("0.9.0", "0.9.1-rc.1", False),
            ("0.9.0", "0.10.0-rc.1", True),
            ("0.9.0-rc.1", "0.10.0", True),
            ("1.0.0-rc.4", "1.0.0", False),
            ("1.0.0-rc.1", "1.1.0-rc.1", False),
            ("1.9.0", "2.0.0-rc.1", True),
        ]
        for before, after, expected in cases:
            with self.subTest(before=before, after=after):
                self.assertEqual(check_api.permits_breaking(
                    {"version": before}, {"version": after}), expected)

    def test_cli_accepts_rc_baseline_without_running_release_tools(self):
        with mock.patch.object(sys, "argv", ["check-api.py", "0.10.0-rc.2",
                                            "--package", "terminal-engine",
                                            "--feature-set", "minimal"]), \
                mock.patch.object(check_api, "compare") as compare, \
                mock.patch.object(check_api.os, "chdir"):
            check_api.main()
        compare.assert_called_once_with("0.10.0-rc.2", ["terminal-engine"], ["minimal"])

    def test_cli_rejects_noncanonical_baseline_before_running_tools(self):
        for version in ("0.10.0-rc.0", "0.10.0-rc.01", "0.10.0-beta.1",
                        "00.10.0", "0.10.0+build", "../0.10.0"):
            with self.subTest(version=version), \
                    mock.patch.object(sys, "argv", ["check-api.py", version]), \
                    mock.patch.object(sys, "stderr", new=io.StringIO()), \
                    mock.patch.object(check_api, "compare") as compare:
                with self.assertRaises(SystemExit) as error:
                    check_api.main()
                self.assertEqual(error.exception.code, 2)
                compare.assert_not_called()


class ForeignTypes(unittest.TestCase):
    def test_optional_renderer_types_do_not_leak_into_core(self):
        types = {"wgpu_types": ["wgpu_types::TextureFormat"]}
        for features in ("minimal", "default"):
            self.assertTrue(api_surface.boundary_errors("terminal-engine", features, types))
        self.assertFalse(api_surface.boundary_errors("terminal-engine", "all", types))
        self.assertTrue(api_surface.boundary_errors("terminal-engine", "all", {"iroh": []}))

    def test_type_path_can_stay_identical_across_incompatible_dependencies(self):
        surface = {"index": {"1": {"crate_id": 0, "visibility": "public",
                                  "inner": {"use": {"id": 2}}}},
                   "paths": {"2": {"crate_id": 1, "path": ["wgpu_types", "TextureFormat"]}},
                   "external_crates": {"1": {"name": "wgpu_types"}}}
        def package(version):
            return {"dependencies": [{"kind": None, "name": "wgpu", "req": version}]}

        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "public.json"
            path.write_text(json.dumps(surface))
            report = Path(directory) / "report.json"
            errors = api_surface.report(path, path, report, package="terminal-engine",
                                        feature_set="default", baseline_package=package("^31"),
                                        current_package=package("^32"))
            self.assertTrue(errors)
            self.assertEqual(json.loads(report.read_text())["changed_requirements"], ["wgpu"])

    def test_impl_headers_and_definition_bounds_are_public_dependencies(self):
        def item(kind, data, visibility="public"):
            return {"crate_id": 0, "visibility": visibility, "attrs": [], "inner": {kind: data}}

        foreign = {"resolved_path": {"id": 90}}
        doc = {
            "index": {
                "1": item("struct", {"kind": "unit", "generics": {"bound": foreign}}),
                "2": item("impl", {"blanket_impl": None, "is_synthetic": False,
                                    "trait": {"id": 91}, "for": {"id": 1}}, "default"),
                "3": item("impl", {"blanket_impl": {"generic": "T"}, "is_synthetic": False,
                                    "trait": {"id": 92}}, "default"),
                # Unreachable enums must not crash inventory generation.
                "4": item("enum", {}),
                "5": {**item("enum", {"variants": []}), "attrs": ["non_exhaustive"]},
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


class ConstructionContracts(unittest.TestCase):
    @staticmethod
    def item(name, kind, data, *, attrs=(), visibility="public"):
        return {"name": name, "crate_id": 0, "visibility": visibility,
                "attrs": list(attrs), "inner": {kind: data}}

    @staticmethod
    def inventory(index, paths):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "public.json"
            path.write_text(json.dumps({
                "index": index, "paths": paths, "external_crates": {},
            }))
            return api_surface.surface(path)

    def test_struct_literals_respect_shape_privacy_and_non_exhaustive(self):
        index = {
            "20": self.item("value", "struct_field", "u8"),
            "21": self.item("secret", "struct_field", "u8", visibility="default"),
        }
        cases = [
            ("Named", {"plain": {"fields": [20], "has_stripped_fields": False}},
             (), True, ["value"], False),
            ("OpenNamed", {"plain": {"fields": [20], "has_stripped_fields": False}},
             ("non_exhaustive",), False, ["value"], False),
            ("Stripped", {"plain": {"fields": [20], "has_stripped_fields": True}},
             (), False, ["value"], True),
            ("Private", {"plain": {"fields": [20, 21], "has_stripped_fields": False}},
             (), False, ["value"], True),
            ("Tuple", {"tuple": [20]}, (), True, ["0"], False),
            ("OpenTuple", {"tuple": [20]}, ("non_exhaustive",), False, ["0"], False),
            ("PrivateTuple", {"tuple": [20, None]}, (), False, ["0"], True),
            ("Unit", "unit", (), True, [], False),
            ("OpenUnit", "unit", ("non_exhaustive",), False, [], False),
            ("Empty", {"plain": {"fields": [], "has_stripped_fields": False}},
             (), True, [], False),
        ]
        paths = {}
        expected = {}
        for identifier, (name, shape, attrs, constructible, fields, private) in enumerate(cases):
            index[str(identifier)] = self.item(name, "struct", {"kind": shape}, attrs=attrs)
            paths[str(identifier)] = {"crate_id": 0, "path": ["local", name]}
            expected[f"local::{name}"] = {
                "kind": shape if isinstance(shape, str) else next(iter(shape)),
                "extensibility": "open" if attrs else "closed",
                "constructible": constructible,
                "public_fields": fields,
                "has_private_fields": private,
            }
        # Public definitions without a reachable rustdoc path are not consumer APIs.
        index["30"] = self.item("Unreachable", "struct", {"kind": "unit"})
        self.assertEqual(self.inventory(index, paths)["structs"], expected)

    def test_variant_extensibility_is_independent_of_parent_enum(self):
        index = {
            "1": self.item("Open", "enum", {"variants": [3, 4]}, attrs=("non_exhaustive",)),
            "2": self.item("Closed", "enum", {"variants": [5, 6, 7, 8]}),
            "3": self.item("Unit", "variant", {"kind": "plain"}, visibility="default"),
            "4": self.item("Tuple", "variant", {"kind": {"tuple": [20]}},
                           visibility="default"),
            "5": self.item("OpenUnit", "variant", {"kind": "plain"},
                           attrs=("non_exhaustive",), visibility="default"),
            "6": self.item("OpenTuple", "variant", {"kind": {"tuple": [20]}},
                           attrs=("non_exhaustive",), visibility="default"),
            "7": self.item("Named", "variant",
                           {"kind": {"struct": {"fields": [21], "has_stripped_fields": False}}},
                           visibility="default"),
            "8": self.item("OpenNamed", "variant",
                           {"kind": {"struct": {"fields": [21], "has_stripped_fields": False}}},
                           attrs=("non_exhaustive",), visibility="default"),
            "20": self.item("0", "struct_field", "u8", visibility="default"),
            "21": self.item("value", "struct_field", "u8", visibility="default"),
        }
        paths = {
            "1": {"crate_id": 0, "path": ["local", "Open"]},
            "2": {"crate_id": 0, "path": ["local", "Closed"]},
        }
        result = self.inventory(index, paths)
        self.assertEqual(result["enums"], {"local::Open": "open", "local::Closed": "closed"})
        expected = {
            "local::Open::Unit": ("unit", "closed", True, []),
            "local::Open::Tuple": ("tuple", "closed", True, ["0"]),
            "local::Closed::OpenUnit": ("unit", "open", False, []),
            "local::Closed::OpenTuple": ("tuple", "open", False, ["0"]),
            "local::Closed::Named": ("struct", "closed", True, ["value"]),
            "local::Closed::OpenNamed": ("struct", "open", False, ["value"]),
        }
        self.assertEqual(result["variants"], {
            name: {"kind": kind, "extensibility": extensibility,
                   "constructible": constructible, "public_fields": fields,
                   "has_private_fields": False}
            for name, (kind, extensibility, constructible, fields) in expected.items()
        })


if __name__ == "__main__":
    unittest.main()
