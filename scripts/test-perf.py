#!/usr/bin/env python3
"""Fast capture-integrity and budget checks; no engine workloads or builds."""

import copy
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("pty_perf", HERE / "pty-perf.py")
pty = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pty)


class Comparisons(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.context = {"host": "test", "system": "Linux", "release": "test", "machine": "test", "label": "release,shared-io"}

    def records(self, kind, digest):
        records = []
        for run in range(3):
            if kind == "perf":
                record = {
                    "schema_version": 1, "workload": "json", "identity": {"rounds": 4},
                    "context": self.context, "label": "release,shared-io", "run": run,
                    "binary_sha256": digest, "command": ["example", "4"],
                    "metrics": {
                        "latency_us": {"value": 10, "unit": "us", "direction": "lower"},
                        "speed": {"value": 100, "unit": "mib_s", "direction": "higher"},
                    },
                }
            else:
                fields = set(pty.IDENTITY) | set(pty.SCHEMA_METRICS[2]) | pty.V2_WORKLOAD_FIELDS | pty.MIXED_OUTPUT_FIELDS
                record = dict.fromkeys(fields, 1)
                record.update(schema_version=2, backend=6, sessions=4, cpus=2, shard_limit=0,
                              single_max_us=10, idle_voluntary_context_switches=1,
                              _perf_binary_sha256=digest, _perf_run=run, _perf_context=self.context)
            records.append(record)
        return records

    def compare(self, kind, before, after, *options):
        paths = [Path(self.directory.name) / name for name in ("before.jsonl", "after.jsonl")]
        for path, records in zip(paths, (before, after)):
            path.write_text("".join(json.dumps(record) + "\n" for record in records))
        script = HERE / ("perf.py" if kind == "perf" else "pty-perf.py")
        result = subprocess.run([sys.executable, str(script), "compare", *map(str, paths), *options], capture_output=True, text=True, timeout=5)
        self.assertNotIn("Traceback", result.stderr)
        return result

    def test_release_provenance(self):
        for kind in ("perf", "pty"):
            before, after = self.records(kind, "a" * 64), self.records(kind, "b" * 64)
            with self.subTest(kind=kind, case="distinct"):
                self.assertEqual(self.compare(kind, before, after, "--release-comparison").returncode, 0)
            with self.subTest(kind=kind, case="same"):
                result = self.compare(kind, before, before, "--release-comparison")
                self.assertEqual(result.returncode, 2)
                self.assertIn("same binary", result.stderr)
            for failure in ("missing", "mixed", "duplicate", "imported", "unlabelled", "too_few", "host", "case"):
                invalid = copy.deepcopy(after)
                digest_key = "binary_sha256" if kind == "perf" else "_perf_binary_sha256"
                run_key = "run" if kind == "perf" else "_perf_run"
                context_key = "context" if kind == "perf" else "_perf_context"
                if failure == "missing":
                    del invalid[0][digest_key]
                elif failure == "mixed":
                    invalid[0][digest_key] = "c" * 64
                elif failure == "duplicate":
                    invalid[1][run_key] = 0
                elif failure == "imported":
                    for record in invalid:
                        record[context_key] = None if kind == "perf" else {}
                elif failure == "unlabelled":
                    for record in invalid:
                        if kind == "perf":
                            record["label"] = ""
                        else:
                            record[context_key]["label"] = ""
                elif failure == "too_few":
                    invalid.pop()
                elif failure == "host":
                    invalid[0][context_key]["host"] = "other"
                else:
                    if kind == "perf":
                        invalid[0]["identity"]["rounds"] = 8
                    else:
                        invalid[0]["sessions"] = 8
                with self.subTest(kind=kind, case=failure):
                    self.assertEqual(self.compare(kind, before, invalid, "--release-comparison", "--min-runs", "1").returncode, 2)

    def test_absolute_budgets_ignore_relative_noise_gates(self):
        for kind, field, limit in (("perf", "latency_us", 10), ("pty", "single_max_us", 10), ("pty", "idle_voluntary_context_switches", 1)):
            before, after = self.records(kind, "a" * 64), self.records(kind, "b" * 64)
            with self.subTest(kind=kind, field=field, case="boundary"):
                self.assertEqual(self.compare(kind, before, after, "--budget", f"{field}:{limit}").returncode, 0)
            if kind == "perf":
                after[0]["metrics"][field]["value"] = limit + 1
            else:
                after[0][field] = limit + 1
            with self.subTest(kind=kind, field=field, case="breach"):
                self.assertEqual(self.compare(kind, before, after, "--budget", f"{field}:{limit}", "--noise-multiplier", "1000").returncode, 1)
            with self.subTest(kind=kind, field=field, case="missing"):
                self.assertEqual(self.compare(kind, before, after, "--budget", "absent:1").returncode, 2)

    def test_throughput_floor(self):
        before, after = self.records("perf", "a" * 64), self.records("perf", "b" * 64)
        self.assertEqual(self.compare("perf", before, after, "--budget", "speed:100").returncode, 0)
        after[0]["metrics"]["speed"]["value"] = 99
        self.assertEqual(self.compare("perf", before, after, "--budget", "speed:100").returncode, 1)

    def test_budget_fields_need_only_candidate_measurements(self):
        for kind, field, limit in (("perf", "latency_us", 10), ("perf", "speed", 100), ("pty", "single_max_us", 10), ("pty", "idle_voluntary_context_switches", 1)):
            for missing_runs in ((0,), (0, 1, 2)):
                before, after = self.records(kind, "a" * 64), self.records(kind, "b" * 64)
                for run in missing_runs:
                    del (before[run]["metrics"] if kind == "perf" else before[run])[field]
                with self.subTest(kind=kind, field=field, missing_runs=missing_runs):
                    result = self.compare(kind, before, after, "--budget", f"{field}:{limit}", "--details")
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertIn(f"budget ok {field}:", result.stdout)
                    self.assertNotIn(f"ok: {field}:", result.stdout)
                    if kind == "perf":
                        after[0]["metrics"][field]["value"] = limit - 1 if field == "speed" else limit + 1
                    else:
                        after[0][field] = limit + 1
                    result = self.compare(kind, before, after, "--budget", f"{field}:{limit}")
                    self.assertEqual(result.returncode, 1, result.stderr)
                    self.assertIn(f"BUDGET FAIL {field}:", result.stdout)

    def test_budget_rejects_missing_and_invalid_candidate_measurements(self):
        for kind, field, limit in (("perf", "latency_us", 10), ("pty", "single_max_us", 10)):
            for missing_runs in ((0,), (0, 1, 2)):
                before, after = self.records(kind, "a" * 64), self.records(kind, "b" * 64)
                for run in missing_runs:
                    del (after[run]["metrics"] if kind == "perf" else after[run])[field]
                with self.subTest(kind=kind, missing_runs=missing_runs):
                    self.assertEqual(self.compare(kind, before, after, "--budget", f"{field}:{limit}").returncode, 2)
            for value in (float("nan"), float("inf"), -1, None, True, "10"):
                before, after = self.records(kind, "a" * 64), self.records(kind, "b" * 64)
                if kind == "perf":
                    after[0]["metrics"][field]["value"] = value
                else:
                    after[0][field] = value
                with self.subTest(kind=kind, value=value):
                    self.assertEqual(self.compare(kind, before, after, "--budget", f"{field}:{limit}").returncode, 2)
            for value in ("nan", "inf", "-1", "invalid"):
                with self.subTest(kind=kind, limit=value):
                    self.assertEqual(self.compare(kind, before, self.records(kind, "b" * 64), "--budget", f"{field}:{value}").returncode, 2)

    def test_generic_relative_metrics_keep_matching_definitions(self):
        for failure in ("missing", "unit", "direction"):
            before, after = self.records("perf", "a" * 64), self.records("perf", "b" * 64)
            if failure == "missing":
                del before[0]["metrics"]["latency_us"]
                options = ()
            else:
                before[0]["metrics"]["latency_us"][failure] = "ms" if failure == "unit" else "higher"
                options = ("--budget", "latency_us:10")
            with self.subTest(failure=failure):
                self.assertEqual(self.compare("perf", before, after, *options).returncode, 2)

    def test_candidate_only_budget_keeps_other_relative_gates(self):
        for kind, field, other, value in (("perf", "latency_us", "speed", 1), ("pty", "single_max_us", "single_p95_us", 1000)):
            before, after = self.records(kind, "a" * 64), self.records(kind, "b" * 64)
            for record in before:
                del (record["metrics"] if kind == "perf" else record)[field]
            for record in after:
                if kind == "perf":
                    record["metrics"][other]["value"] = value
                else:
                    record[other] = value
            options = ("--fail-on-regression",) if kind == "perf" else ()
            with self.subTest(kind=kind):
                result = self.compare(kind, before, after, "--budget", f"{field}:10", *options)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn(f"budget ok {field}:", result.stdout)
                self.assertIn(f"{'REVIEW' if kind == 'perf' else 'REGRESSION:'} {other}:", result.stdout)

    def test_sustained_fairness_requires_actual_bulk_progress(self):
        before, after = self.records("pty", "a" * 64), self.records("pty", "b" * 64)
        self.assertEqual(self.compare("pty", before, after, "--require-bulk-progress").returncode, 0)
        for record in after:
            record["mixed_probe_window_busy_bytes"] = 0
        result = self.compare("pty", before, after, "--require-bulk-progress")
        self.assertEqual(result.returncode, 2)
        self.assertIn("no measured competing bulk progress", result.stderr)
        for records in (before, after):
            for record in records:
                record["schema_version"] = 1
                record["mixed_probe_window_busy_bytes"] = 1
        result = self.compare("pty", before, after, "--require-bulk-progress")
        self.assertEqual(result.returncode, 2)
        self.assertIn("sustained fairness requires schema 2", result.stderr)
        for records in (before, after):
            for record in records:
                record["schema_version"] = 2
                record["mixed_probe_window_busy_bytes"] = 1
                record["mixed_busy_peers"] = 0
        result = self.compare("pty", before, after, "--require-bulk-progress")
        self.assertEqual(result.returncode, 2)
        self.assertIn("requires competing busy peers", result.stderr)


if __name__ == "__main__":
    unittest.main()
