"""Shared opt-in release provenance and absolute performance budgets."""

import argparse
import math
import re


def budget_spec(value):
    try:
        field, raw = value.rsplit(":", 1)
        limit = float(raw)
        if not field or not math.isfinite(limit) or limit < 0:
            raise ValueError()
        return field, limit
    except ValueError:
        raise argparse.ArgumentTypeError("expected FIELD:FINITE_NONNEGATIVE_LIMIT") from None


def comparison_options(parser):
    parser.add_argument(
        "--budget", action="append", type=budget_spec, default=[],
        help="absolute candidate limit FIELD:VALUE; check every run, ceiling for lower-is-better, floor for throughput; repeat by field; breaches exit 1",
    )
    parser.add_argument(
        "--release-comparison", action="store_true",
        help="require captured host/build context, independent runs and distinct stable binary SHA-256 values",
    )


def release_pair(before, after, *, digest_key="binary_sha256", run_key="run",
                 context_key="context", label_key="label"):
    """Reject missing, mixed or identical executable provenance before release claims."""
    digests = []
    for records in (before, after):
        if len(records) < 3:
            raise ValueError("release comparisons require at least three independent runs")
        hashes = set()
        runs = set()
        for record in records:
            digest = record.get(digest_key)
            if not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{64}", digest):
                raise ValueError("release comparison requires a recorded binary SHA-256")
            hashes.add(digest)
            run = record.get(run_key)
            if isinstance(run, bool) or not isinstance(run, int) or run < 0 or run in runs:
                raise ValueError("release comparison requires unique independent integer run IDs")
            runs.add(run)
            context = record.get(context_key)
            if not isinstance(context, dict) or any(
                not context.get(field) for field in ("host", "system", "release", "machine")
            ):
                raise ValueError("release comparison requires captured host context, not imported output")
            label = context.get("label") if label_key is None else record.get(label_key)
            if not isinstance(label, str) or not label.strip():
                raise ValueError("release comparison requires a build profile/features label")
        if len(hashes) != 1:
            raise ValueError("release comparison contains multiple binaries within one case")
        digests.append(hashes.pop())
    if digests[0] == digests[1]:
        raise ValueError("release comparison rejects the same binary SHA-256 in both captures")


def check_budgets(values, budgets):
    """Absolute limits do not widen when the baseline or measured noise gets worse."""
    failures = 0
    for field, limit in budgets:
        if field not in values:
            raise ValueError(f"budget metric {field!r} is absent; no budget was checked")
        value, direction = values[field]
        failed = value > limit if direction == "lower" else value < limit
        failures += failed
        relation = "<=" if direction == "lower" else ">="
        print(f"  {'BUDGET FAIL' if failed else 'budget ok'} {field}: {value:.3f} {relation} {limit:g}")
    return failures
