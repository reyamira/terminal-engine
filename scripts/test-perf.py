#!/usr/bin/env python3
"""Fast checks for false signals, mismatched workloads, and incomplete captures."""

import contextlib
import io
import json
import runpy
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace

perf = runpy.run_path(str(Path(__file__).with_name("perf.py")))


class RegressionTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.args = SimpleNamespace(
            baseline=str(Path(self.directory.name) / "before.jsonl"),
            candidate=str(Path(self.directory.name) / "after.jsonl"),
            min_runs=3,
            percent=20,
            noise_multiplier=3,
            floor={},
            details=False,
            fail_on_regression=False,
        )

    def records(self, values, unit="us", direction="lower"):
        return [
            dict(
                schema_version=1,
                workload="json",
                label="release",
                context=None,
                identity={"lines": 64},
                run=run,
                metrics={"work": perf["measurement"](value, unit, direction)},
            )
            for run, value in enumerate(values)
        ]

    def compare(self, before, after):
        for path, records in (
            (self.args.baseline, before),
            (self.args.candidate, after),
        ):
            Path(path).write_text(
                "".join(json.dumps(record) + "\n" for record in records)
            )
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            status = perf["compare"](self.args)
        return status, output.getvalue()

    def test_signal_is_advisory_unless_requested(self):
        before, after = self.records([1000] * 3), self.records([2000] * 3)
        status, output = self.compare(before, after)
        self.assertEqual(status, 0)
        self.assertIn("REVIEW work", output)
        self.args.fail_on_regression = True
        self.assertEqual(self.compare(before, after)[0], 1)

    def test_direction_floors_noise_and_outlier(self):
        self.args.fail_on_regression = True
        for old, new, expected in (
            ([1000] * 3, [1001] * 3, 0),
            ([1000] * 3, [1000, 1000, 100000], 0),
            ([500, 1000, 1500], [1000, 1500, 2000], 0),
            ([0] * 3, [500] * 3, 1),
        ):
            with self.subTest(old=old, new=new):
                self.assertEqual(
                    self.compare(self.records(old), self.records(new))[0], expected
                )
        self.assertEqual(
            self.compare(
                self.records([100] * 3, "mib_s", "higher"),
                self.records([50] * 3, "mib_s", "higher"),
            )[0],
            1,
        )

    def test_missing_cases_metrics_and_independent_runs_fail(self):
        before = self.records([1000] * 3)
        for change in ("identity", "context", "metrics", "run"):
            after = self.records([1000] * 3)
            after[0][change] = {"different": 1} if change != "run" else 1
            with self.subTest(change=change), self.assertRaises((ValueError, KeyError)):
                self.compare(before, after)
        with self.assertRaisesRegex(ValueError, "at least 3"):
            self.compare(before[:2], before)

    def test_session_inputs_separate_policies_but_not_journal_sizes(self):
        args = SimpleNamespace(workload="session", identity=[], metric=[])
        raw = dict(
            schema_version=1,
            cycles=2,
            lines=64,
            views=4,
            journal_policy=0,
            recorded_feed_p95_us=1000,
            journal_bytes=1234,
        )
        first = perf["normalize"](json.dumps(raw), args)[0]
        raw.update(journal_policy=1, journal_bytes=4567)
        second = perf["normalize"](json.dumps(raw), args)[0]
        self.assertNotEqual(first["identity"], second["identity"])
        self.assertNotIn("journal_bytes", first["identity"])
        self.assertEqual(first["diagnostics"]["journal_bytes"], 1234)
        raw["recorded_feed_p95_us"] = float("nan")
        with self.assertRaisesRegex(ValueError, "finite nonnegative"):
            perf["normalize"](json.dumps(raw), args)

    def test_json_adapter_keeps_explicit_units_and_inputs(self):
        args = SimpleNamespace(
            workload="json", identity=["frames"], metric=[["fps", "count", "higher"]]
        )
        record = perf["normalize"]('{"frames":7,"fps":900,"encoded_bytes":512}', args)[
            0
        ]
        self.assertEqual(record["identity"], {"frames": 7})
        self.assertEqual(record["metrics"]["fps"]["direction"], "higher")
        with self.assertRaisesRegex(ValueError, "duplicate cases"):
            perf["normalize"]('{"frames":7,"fps":900}\n{"frames":7,"fps":800}', args)

    def test_truncated_remote_output_is_not_a_capture(self):
        with self.assertRaisesRegex(ValueError, "complete local remote_perf"):
            perf["normalize"](
                "phase=direct samples=33 echo_median_us=100 echo_p95_us=200 echo_p99_us=300 echo_max_us=400\n",
                SimpleNamespace(workload="remote"),
            )


if __name__ == "__main__":
    unittest.main()
