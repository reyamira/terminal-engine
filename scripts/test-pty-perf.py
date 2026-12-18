#!/usr/bin/env python3
"""Fast, synthetic checks for the opt-in performance comparator."""

import contextlib
import copy
import io
import json
import runpy
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace


perf = runpy.run_path(str(Path(__file__).with_name("pty-perf.py")))


class ComparisonTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.record = dict.fromkeys(perf["METRICS"], 1000)
        self.record.update(schema_version=1, backend=6, sessions=2, shard_limit=0, cpus=8, burst_bytes=65536, mixed_busy_peers=1)
        self.args = SimpleNamespace(
            baseline=str(Path(self.directory.name) / "before.jsonl"),
            candidate=str(Path(self.directory.name) / "after.jsonl"),
            min_runs=3, allow_unmatched=False, details=False,
            budget=[], release_comparison=False, require_bulk_progress=False,
            latency_percent=15, latency_floor=100,
            throughput_percent=15, throughput_floor=1,
            memory_percent=10, memory_floor=1024, noise_multiplier=3,
            cpu_percent=15, cpu_floor=100,
            resources_percent=0, resources_floor=0,
        )

    def compare(self, before, after):
        for path, records in ((self.args.baseline, before), (self.args.candidate, after)):
            Path(path).write_text("".join(json.dumps(record) + "\n" for record in records))
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            status = perf["compare"](self.args)
        return status, output.getvalue()

    def test_latency_throughput_and_memory_regressions(self):
        after = dict(self.record, single_p95_us=1500, nul_mib_s=500, active_rss_kib=4000)
        status, output = self.compare([self.record] * 3, [after] * 3)
        self.assertEqual(status, 1)
        for metric in ("single_p95_us", "nul_mib_s", "active_rss_kib"):
            self.assertIn(f"REGRESSION: {metric}", output)
        self.assertIn("3 metric regressions", output)

    def test_improvements_and_absolute_floor(self):
        after = dict(self.record, single_p95_us=1001, nul_mib_s=2000, active_rss_kib=1500)
        self.assertEqual(self.compare([self.record] * 3, [after] * 3)[0], 0)

    def test_median_resists_outlier_and_noise_blocks_unstable_change(self):
        outlier = dict(self.record, single_p95_us=100000)
        self.assertEqual(self.compare([self.record] * 3, [self.record, self.record, outlier])[0], 0)
        before = [dict(self.record, single_p95_us=value) for value in (500, 1000, 1500)]
        after = [dict(self.record, single_p95_us=value) for value in (1000, 1500, 2000)]
        self.assertEqual(self.compare(before, after)[0], 0)

    def test_zero_baseline_does_not_hide_absolute_regression(self):
        before = dict(self.record, single_p95_us=0)
        self.assertEqual(self.compare([before] * 3, [self.record] * 3)[0], 1)

    def test_workload_and_host_must_match(self):
        for changed in ({"cpus": 4}, {"shard_limit": 4}, {"nul_bytes": 42}, {"_perf_context": {"host": "other"}}):
            with self.subTest(changed=changed), self.assertRaisesRegex(ValueError, "no matching cases"):
                self.compare([self.record] * 3, [dict(self.record, **changed)] * 3)

    def test_legacy_capture_matches_only_default_single_cycle(self):
        for context in (None, {"host": "same"}):
            before = self.record.copy()
            after = dict(before, endurance_cycle=0, endurance_cycles=1, malloc_trim=0, single_p95_us=2000)
            if context is not None:
                before["_perf_context"] = context
                after["_perf_context"] = dict(context, allocator_environment={})
            status, output = self.compare([before] * 3, [after] * 3)
            self.assertEqual(status, 1)
            self.assertIn("REGRESSION: single_p95_us", output)
            for change in ({"endurance_cycles": 2}, {"malloc_trim": 1},
                           {"_perf_context": {"host": "same", "allocator_environment": {"MALLOC_ARENA_MAX": "2"}}}):
                with self.subTest(change=change), self.assertRaisesRegex(ValueError, "no matching cases"):
                    self.compare([before] * 3, [dict(after, **change)] * 3)

    def test_unmatched_cases_and_short_runs_are_not_success(self):
        extra = dict(self.record, sessions=4)
        with self.assertRaisesRegex(ValueError, "unmatched cases"):
            self.compare([self.record] * 3, [self.record] * 3 + [extra] * 3)
        self.args.allow_unmatched = True
        self.assertEqual(self.compare([self.record] * 3, [self.record] * 3 + [extra] * 3)[0], 0)
        with self.assertRaisesRegex(ValueError, "at least 3 runs"):
            self.compare([self.record] * 2, [self.record] * 3)

    def test_invalid_metrics_are_not_success(self):
        for value in (float("nan"), -1, None, True):
            with self.subTest(value=value), self.assertRaisesRegex(ValueError, "finite nonnegative"):
                self.compare([self.record] * 3, [dict(self.record, nul_mib_s=value)] * 3)
        incomplete = copy.copy(self.record)
        del incomplete["nul_mib_s"]
        with self.assertRaisesRegex(ValueError, "missing fields"):
            self.compare([self.record] * 3, [incomplete] * 3)

    def v2_record(self):
        record = dict(self.record, schema_version=2, backend=-1)
        record.update(dict.fromkeys(perf["SCHEMA_METRICS"][2], 1000))
        record.update(dict.fromkeys(perf["V2_WORKLOAD_FIELDS"], 4))
        record.update(dict.fromkeys(perf["MIXED_OUTPUT_FIELDS"], 65536))
        return record

    def test_v2_variable_bulk_volume_matches_but_workload_changes_do_not(self):
        before = self.v2_record()
        after = dict(before, mixed_bytes=131072, mixed_probe_window_busy_bytes=98304,
                     mixed_busy_completions=2)
        status, output = self.compare([before] * 3, [after] * 3)
        self.assertEqual(status, 0)
        self.assertIn("default, schema=2", output)
        self.assertIn("Bulk activity: mixed_probe_window_busy_bytes", output)
        for changed in ({"mixed_windows": 8}, {"half_busy_busy_peers": 2},
                        {"printable_mixed_rounds": 8}, {"escape_mixed_samples": 8},
                        {"nul_bytes": 42}):
            with self.subTest(changed=changed), self.assertRaisesRegex(ValueError, "no matching cases"):
                self.compare([before] * 3, [dict(before, **changed)] * 3)

    def test_v2_new_latency_throughput_and_cpu_metrics_detect_regressions(self):
        before = self.v2_record()
        after = dict(before, printable_mixed_p95_us=1500, escape_mixed_mib_s=500,
                     mixed_cpu_us=1500)
        status, output = self.compare([before] * 3, [after] * 3)
        self.assertEqual(status, 1)
        for metric in ("printable_mixed_p95_us", "escape_mixed_mib_s", "mixed_cpu_us"):
            self.assertIn(f"REGRESSION: {metric}", output)

    def test_v1_and_v2_workloads_never_match(self):
        v2 = dict(self.v2_record(), backend=6)
        with self.assertRaisesRegex(ValueError, "no matching cases"):
            self.compare([self.record] * 3, [v2] * 3)
        with self.assertRaisesRegex(ValueError, "finite nonnegative"):
            self.compare([dict(self.record, backend=-1)] * 3, [v2] * 3)

    def test_v2_requires_new_metrics_and_workload_fields(self):
        for field in ("printable_mixed_p95_us", "mixed_windows", "escape_mixed_probe_window_busy_bytes"):
            record = self.v2_record()
            del record[field]
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, "missing fields"):
                self.compare([record] * 3, [record] * 3)

    def test_v2_retention_keeps_ordered_cycle_series(self):
        record = self.v2_record()
        record.update(endurance_cycles=2, malloc_trim=0)
        for suffix in ("rss_kib", "anonymous_rss_kib", "malloc_in_use_kib", "malloc_free_kib", "threads", "fds"):
            record[f"final_{suffix}"] = 100
        records = [dict(record, endurance_cycle=cycle) for cycle in range(2)]
        Path(self.args.baseline).write_text("".join(json.dumps(item) + "\n" for item in records))
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            status = perf["retention"](SimpleNamespace(capture=self.args.baseline, window=4))
        self.assertEqual(status, 0)
        summary = json.loads(output.getvalue())
        self.assertEqual(summary["schema_version"], 2)
        self.assertEqual(summary["last_rss_kib"], 100)


if __name__ == "__main__":
    unittest.main()
