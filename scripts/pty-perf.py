#!/usr/bin/env python3
"""Record and compare pty_scale JSONL results. No builds or CI hooks.

Build pty_scale in release mode with shared-io first. Use the same build profile,
features, host, CPU settings and idle system for both captures. Example:
  python3 scripts/pty-perf.py record --binary target/graphics/release/examples/pty_scale --output before.jsonl
  python3 scripts/pty-perf.py record --binary target/graphics/release/examples/pty_scale --output after.jsonl
  python3 scripts/pty-perf.py compare before.jsonl after.jsonl

Existing flat pty_scale JSONL files also work. Their host/build compatibility is
not recorded; the operator must check it. Do not mix raw and captured records.
Compare uses per-case medians, relative and absolute floors, and a MAD noise
margin. Explicit --budget limits check every candidate run without noise allowances.
Use --release-comparison with labelled captures to reject absent provenance and
identical binaries. Use --require-bulk-progress for sustained schema 2 fairness.
Rerun flagged cases before acting. Exit codes: 0 no regressions, 1 regressions,
2 invalid or incomparable input. Nothing runs automatically in CI.
"""

import argparse
import hashlib
import os
import json
import math
import platform
import statistics
import subprocess
import sys
from collections import defaultdict
from itertools import chain
from pathlib import Path

from perf_budget import check_budgets, comparison_options, release_pair


LATENCY_PREFIXES = ("startup", "single", "parallel_probe", "mixed", "half_busy", "nul", "printable", "escape", "exit")
METRICS = {
    **{f"{prefix}_{percentile}_us": "latency" for prefix in LATENCY_PREFIXES for percentile in ("p50", "p95", "p99")},
    **{f"{prefix}_mib_s": "throughput" for prefix in ("nul", "printable", "escape")},
    **{f"{prefix}_{kind}_kib": "memory" for prefix in ("idle", "active") for kind in ("rss", "vm")},
}
MIXED_PREFIXES = ("mixed", "half_busy", "printable_mixed", "escape_mixed")
SCHEMA_METRICS = {
    1: METRICS,
    2: {
        **METRICS,
        **{f"{prefix}_{percentile}_us": "latency" for prefix in ("printable_mixed", "escape_mixed") for percentile in ("p50", "p95", "p99")},
        **{f"{prefix}_mib_s": "throughput" for prefix in MIXED_PREFIXES},
        **{f"{prefix}_cpu_us": "cpu" for prefix in MIXED_PREFIXES},
    },
}
# Sustained bulk volume depends on service speed; it is measured, not configured.
MIXED_OUTPUT_FIELDS = {
    f"{prefix}_{suffix}" for prefix in MIXED_PREFIXES
    for suffix in ("bytes", "probe_window_busy_bytes", "busy_completions")
}
V2_WORKLOAD_FIELDS = {
    f"{prefix}_{suffix}" for prefix in MIXED_PREFIXES
    for suffix in ("rounds", "windows", "busy_peers", "samples")
}
# Older flat records may not include process CPU and resource counts.
OPTIONAL_METRICS = {
    **{f"{prefix}_cpu_us": "cpu" for prefix in ("idle", "active", "shutdown")},
    **{f"{prefix}_{kind}": "resources" for prefix in ("idle", "active", "final") for kind in ("threads", "fds")},
    **{f"{prefix}_max_us": "latency" for prefix in (*LATENCY_PREFIXES, "printable_mixed", "escape_mixed")},
    "idle_voluntary_context_switches": "wakeups",
}
IDENTITY = ("schema_version", "backend", "sessions", "shard_limit", "cpus", "burst_bytes", "mixed_busy_peers")
# Before endurance support, every process ran one cycle without explicit trimming.
LEGACY_DEFAULTS = {"endurance_cycle": 0, "endurance_cycles": 1, "malloc_trim": 0}


def case_key(record):
    # Configured work and probe counts must match. Schema 2 bulk output varies.
    measured = MIXED_OUTPUT_FIELDS if record["schema_version"] == 2 else set()
    fields = set(IDENTITY) | {
        key for key in record
        if key.endswith(("_rounds", "_bytes", "_samples", "_cycles", "_cycle", "_windows", "_busy_peers"))
        and key not in measured
    }
    fields.update(LEGACY_DEFAULTS)
    context = record.get("_perf_context")
    if context is not None and "allocator_environment" not in context:
        # Legacy captures did not record allocator overrides. Never match known overrides.
        context = dict(context, allocator_environment={})
    return json.dumps(context, sort_keys=True), tuple(
        (key, record[key] if key in record else LEGACY_DEFAULTS[key]) for key in sorted(fields)
    )


def validate_numbers(record, source):
    if not isinstance(record, dict):
        raise ValueError(f"{source}: expected a JSON object")
    for key, value in record.items():
        if key == "_perf_binary_sha256":
            if not isinstance(value, str) or len(value) != 64 or any(char not in "0123456789abcdef" for char in value):
                raise ValueError(f"{source}: invalid binary SHA-256")
            continue
        if key == "_perf_context":
            if not isinstance(value, dict):
                raise ValueError(f"{source}: invalid capture context")
            continue
        default_backend = key == "backend" and value == -1 and record.get("schema_version") == 2
        if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value) or (value < 0 and not default_backend):
            raise ValueError(f"{source}: {key} must be a finite nonnegative number (schema 2 backend may be -1)")
    return record


def validate(record, source):
    validate_numbers(record, source)
    version = record.get("schema_version")
    if version not in SCHEMA_METRICS:
        raise ValueError(f"{source}: unsupported schema_version {version}")
    required = set(IDENTITY) | set(SCHEMA_METRICS[version])
    if version == 2:
        required |= V2_WORKLOAD_FIELDS | MIXED_OUTPUT_FIELDS
    missing = required - record.keys()
    if missing:
        raise ValueError(f"{source}: missing fields: {', '.join(sorted(missing))}")
    backends = (0, 6) if version == 1 else (-1, 0, 6)
    if record["backend"] not in backends or record["sessions"] < 1 or record["cpus"] < 1:
        raise ValueError(f"{source}: invalid backend, sessions or CPU count")
    return record


def read_cases(path):
    cases = defaultdict(list)
    with open(path, encoding="utf-8") as stream:
        for line_number, line in enumerate(stream, 1):
            if line.strip():
                source = f"{path}:{line_number}"
                record = validate(json.loads(line), source)
                key = case_key(record)
                if "_perf_run" in record:
                    run = record["_perf_run"]
                    if isinstance(run, bool) or not isinstance(run, int) or run < 0:
                        raise ValueError(f"{source}: invalid independent run ID")
                    if any(previous.get("_perf_run") == run for previous in cases[key]):
                        raise ValueError(f"{source}: duplicate independent run ID")
                cases[key].append(record)
    if not cases:
        raise ValueError(f"{path}: no benchmark records")
    return cases


def describe(key):
    context, fields = key
    fields = dict(fields)
    backend = {-1: "default", 0: "dedicated", 6: "sharded"}[fields["backend"]]
    host = json.loads(context)
    host = f", host={host.get('host', '?')}" if host else ", unrecorded host"
    return f"{backend}, schema={fields['schema_version']:g}, sessions={fields['sessions']:g}, shards={fields['shard_limit']:g}, cpus={fields['cpus']:g}{host}"


def capture(args):
    binary = str(Path(args.binary).resolve(strict=True))
    with open(binary, "rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    context = {
        "host": platform.node(),
        "system": platform.system(),
        "release": platform.release(),
        "machine": platform.machine(),
        "cpus": os.cpu_count(),
        "label": args.label,
    }
    context["allocator_environment"] = {
        key: os.environ[key]
        for key in ("LD_PRELOAD", "GLIBC_TUNABLES", "MALLOC_ARENA_MAX", "MALLOC_CONF")
        if key in os.environ
    }
    if hasattr(os, "sched_getaffinity"):
        context["cpu_affinity"] = sorted(os.sched_getaffinity(0))
    cpuinfo = Path("/proc/cpuinfo")
    if cpuinfo.exists():
        for line in cpuinfo.read_text().splitlines():
            if line.startswith("model name"):
                context["cpu"] = line.split(":", 1)[1].strip()
                break
    # Exclusive creation protects an existing baseline from accidental replacement.
    with open(args.output, "x", encoding="utf-8") as output:
        for backend in args.backend or ("dedicated", "sharded"):
            for count in args.sessions:
                command = [binary, backend, str(count)]
                if backend != "dedicated" and args.shards:
                    command.append(str(args.shards))
                for run in range(args.warmups + args.runs):
                    environment = dict(os.environ, PTY_SCALE_CYCLES=str(args.cycles))
                    if args.malloc_trim:
                        environment["PERF_MALLOC_TRIM"] = "1"
                    result = subprocess.run(command, check=True, capture_output=True, text=True, timeout=args.timeout, env=environment)
                    records = [validate(json.loads(line), "pty_scale stdout") for line in result.stdout.splitlines()]
                    if len(records) != args.cycles:
                        raise ValueError("pty_scale returned a different cycle count")
                    for cycle, record in enumerate(records):
                        expected_backend = {"default": -1, "dedicated": 0, "sharded": 6}[backend]
                        expected_shards = args.shards if backend != "dedicated" else 0
                        if (record["backend"], record["sessions"], record["shard_limit"]) != (expected_backend, count, expected_shards):
                            raise ValueError("pty_scale returned a different case from the requested case")
                        if args.cycles > 1 and (record.get("endurance_cycle"), record.get("endurance_cycles")) != (cycle, args.cycles):
                            raise ValueError("pty_scale returned different endurance cycle metadata")
                        if run >= args.warmups:
                            record["_perf_binary_sha256"] = digest
                            record["_perf_run"] = run - args.warmups
                            record["_perf_context"] = context
                            output.write(json.dumps(record, sort_keys=True, allow_nan=False) + "\n")
                            output.flush()
                print(f"Recorded {args.runs} runs: {backend}, sessions={count}", file=sys.stderr)
    with open(binary, "rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != digest:
            raise ValueError("binary changed during capture; discard this output")
    return 0


def median_and_noise(records, metric):
    values = [record[metric] for record in records]
    median = statistics.median(values)
    # Scaled median absolute deviation resists a single scheduler outlier.
    noise = 1.4826 * statistics.median(abs(value - median) for value in values)
    return median, noise


def compare(args):
    baseline, candidate = read_cases(args.baseline), read_cases(args.candidate)
    matching = baseline.keys() & candidate.keys()
    missing = baseline.keys() - candidate.keys()
    added = candidate.keys() - baseline.keys()
    for name, cases in (("Baseline-only", missing), ("Candidate-only", added)):
        for key in sorted(cases):
            print(f"{name}: {describe(key)}")
    if not matching:
        raise ValueError("no matching cases (check workload, schema, CPU count and capture context)")
    if args.release_comparison and (missing or added):
        raise ValueError("release comparisons require the same complete case set")
    # Do not report success if part of the requested comparison was omitted.
    if (missing or added) and not args.allow_unmatched:
        raise ValueError("unmatched cases; use --allow-unmatched to compare only the intersection")
    for key in matching:
        if min(len(baseline[key]), len(candidate[key])) < args.min_runs:
            raise ValueError(f"{describe(key)}: need at least {args.min_runs} runs in each input")
    regressions = 0
    for key in sorted(matching):
        before, after = baseline[key], candidate[key]
        if args.release_comparison:
            release_pair(
                before, after, digest_key="_perf_binary_sha256", run_key="_perf_run",
                context_key="_perf_context", label_key=None,
            )
        if args.require_bulk_progress:
            for record in chain(before, after):
                if record["schema_version"] != 2:
                    raise ValueError("sustained fairness requires schema 2; schema 1 has finite competing bursts")
                for prefix in MIXED_PREFIXES:
                    if record[f"{prefix}_busy_peers"] < 1:
                        raise ValueError(f"{prefix}: sustained fairness requires competing busy peers")
                    if any(
                        record[f"{prefix}_{suffix}"] <= 0
                        for suffix in ("probe_window_busy_bytes", "busy_completions")
                    ):
                        raise ValueError(f"{prefix}: no measured competing bulk progress during probes")
        available = {
            metric: kind
            for metric, kind in chain(SCHEMA_METRICS[before[0]["schema_version"]].items(), OPTIONAL_METRICS.items())
            if all(metric in record for record in chain(before, after))
        }
        print(f"Case: {describe(key)}; runs={len(before)}/{len(after)}")
        case_regressions = check_budgets(
            {
                metric: (
                    (min if kind == "throughput" else max)(record[metric] for record in after),
                    "higher" if kind == "throughput" else "lower",
                )
                for metric, kind in available.items()
            },
            args.budget,
        )
        if before[0]["schema_version"] == 2:
            for prefix in MIXED_PREFIXES:
                for suffix in ("probe_window_busy_bytes", "busy_completions"):
                    metric = f"{prefix}_{suffix}"
                    old = statistics.median(record[metric] for record in before)
                    new = statistics.median(record[metric] for record in after)
                    print(f"  Bulk activity: {metric}: {old:g} -> {new:g} (observed volume, not a regression gate)")
        for metric, kind in chain(SCHEMA_METRICS[before[0]["schema_version"]].items(), OPTIONAL_METRICS.items()):
            if any(metric not in record for records in (before, after) for record in records):
                print(f"  Skipped: {metric}: absent from one or more records.")
                continue
            old, old_noise = median_and_noise(before, metric)
            new, new_noise = median_and_noise(after, metric)
            delta = old - new if kind == "throughput" else new - old
            floor = getattr(args, f"{kind}_floor")
            relative = old * getattr(args, f"{kind}_percent") / 100
            margin = max(floor, relative, args.noise_multiplier * max(old_noise, new_noise))
            regressed = delta > margin
            if regressed or args.details:
                change = f"{delta / old * 100:+.1f}%" if old else "n/a (zero baseline)"
                status = "REGRESSION" if regressed else "ok"
                print(f"  {status}: {metric}: {old:.3f} -> {new:.3f}; worse={change}, delta={delta:.3f}, gate={margin:.3f}")
            case_regressions += regressed
        regressions += case_regressions
        if not case_regressions:
            print("  No regressions above the relative, absolute and noise gates.")
    print(f"Compared {len(matching)} matching cases; {regressions} metric regressions.")
    return int(bool(regressions))


def retention(args):
    """Summarize one same-process cycle series per case, without leak gates."""
    cases = defaultdict(list)
    with open(args.capture, encoding="utf-8") as stream:
        for line_number, line in enumerate(stream, 1):
            if not line.strip():
                continue
            record = json.loads(line)
            source = f"{args.capture}:{line_number}"
            validate_numbers(record, source)
            if record.get("schema_version") not in SCHEMA_METRICS:
                raise ValueError(f"{source}: unsupported schema_version")
            if "sessions" in record:
                validate(record, source)
                prefix = "final"
                count = record.get("endurance_cycles")
            else:
                if record["schema_version"] != 1:
                    raise ValueError(f"{source}: unsupported session schema_version")
                prefix = "cycle_released"
                if any(record.get(field, 0) < 1 for field in ("lines", "views", "cycles")):
                    raise ValueError(f"{source}: expected session --per-cycle records")
                count = record.get("cycles")
            fields = ("schema_version", "backend", "sessions", "shard_limit", "cpus", "cycles", "endurance_cycles", "lines", "views", "malloc_trim")
            identity = tuple((field, record[field]) for field in fields if field in record)
            key = json.dumps(record.get("_perf_context"), sort_keys=True), identity, prefix
            series = cases[key]
            if record.get("endurance_cycle") != len(series):
                raise ValueError(f"{source}: expected one ordered same-process series per case; use --runs 1")
            if isinstance(count, bool) or not isinstance(count, (int, float)) or not math.isfinite(count) or count < 2 or count != int(count):
                raise ValueError(f"{source}: retention requires at least two cycles")
            for suffix in ("rss_kib", "anonymous_rss_kib", "malloc_in_use_kib", "malloc_free_kib", "threads", "fds"):
                value = record.get(f"{prefix}_{suffix}")
                if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value) or value < 0:
                    raise ValueError(f"{source}: missing or invalid {prefix}_{suffix}; use Linux glibc")
            if record.get("malloc_trim") == 1:
                value = record.get(f"{prefix}_trimmed_rss_kib")
                if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value) or value < 0:
                    raise ValueError(f"{source}: missing or invalid trimmed RSS")
            series.append(record)
    if not cases:
        raise ValueError(f"{args.capture}: no benchmark records")
    for (_, identity, prefix), series in cases.items():
        case = dict(identity)
        if len(series) != case.get("endurance_cycles", case.get("cycles")):
            raise ValueError(f"{case}: incomplete cycle series")
        window = min(args.window, len(series) // 2)
        first, last = series[:window], series[-window:]
        summary = dict(case, window=window)
        for suffix in ("rss_kib", "anonymous_rss_kib", "malloc_in_use_kib", "malloc_free_kib", "threads", "fds"):
            summary[f"first_{suffix}"] = statistics.median(record[f"{prefix}_{suffix}"] for record in first)
            values = [record[f"{prefix}_{suffix}"] for record in last]
            summary[f"last_{suffix}"] = statistics.median(values)
            summary[f"last_span_{suffix}"] = max(values) - min(values)
        if case.get("malloc_trim") == 1:
            summary["last_trimmed_rss_kib"] = statistics.median(record[f"{prefix}_trimmed_rss_kib"] for record in last)
            summary["last_trim_reclaimed_kib"] = statistics.median(record[f"{prefix}_rss_kib"] - record[f"{prefix}_trimmed_rss_kib"] for record in last)
        print(json.dumps(summary, sort_keys=True, allow_nan=False))
    return 0


def positive_int(value):
    number = int(value)
    if number < 1:
        raise argparse.ArgumentTypeError("must be positive")
    return number


def nonnegative(value):
    number = float(value)
    if not math.isfinite(number) or number < 0:
        raise argparse.ArgumentTypeError("must be finite and nonnegative")
    return number


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    record = commands.add_parser("record", help="run an existing release pty_scale binary; never build")
    record.add_argument("--binary", required=True)
    record.add_argument("--label", default="", help="matching build profile and features; required for release comparisons")
    record.add_argument("--output", required=True, help="new JSONL file; must not exist")
    record.add_argument("--backend", action="append", choices=("default", "dedicated", "sharded"), help="repeat to select backends; default: dedicated and sharded")
    record.add_argument("--sessions", nargs="+", type=positive_int, default=[1, 4, 16, 64, 256])
    record.add_argument("--shards", type=int, choices=range(65), default=0, metavar="0..64", help="default/sharded limit; zero means adaptive")
    record.add_argument("--runs", type=positive_int, default=5)
    record.add_argument("--warmups", type=int, choices=range(101), default=1, metavar="0..100")
    record.add_argument("--timeout", type=positive_int, default=30, help="seconds per benchmark process")
    record.add_argument("--cycles", type=positive_int, default=1, help="spawn/work/release cycles in each benchmark process")
    record.add_argument("--malloc-trim", action="store_true", help="diagnostic: trim glibc after each released checkpoint; changes later cycles")
    record.set_defaults(action=capture)
    check = commands.add_parser("compare", help="compare matching cases from two JSONL captures")
    check.add_argument("baseline")
    check.add_argument("candidate")
    check.add_argument("--min-runs", type=positive_int, default=3)
    check.add_argument("--allow-unmatched", action="store_true")
    check.add_argument("--details", action="store_true", help="also show metrics below the regression gates")
    comparison_options(check)
    check.add_argument("--require-bulk-progress", action="store_true", help="require schema 2 and competing bulk progress in every busy probe case")
    for kind, percent, floor, unit in (
        ("latency", 15, 100, "microseconds"),
        ("throughput", 15, 1, "MiB/s"),
        ("memory", 10, 1024, "KiB"),
        ("cpu", 15, 100, "CPU microseconds"),
        ("resources", 0, 0, "threads or descriptors"),
        ("wakeups", 0, 1, "voluntary context switches per idle window"),
    ):
        check.add_argument(f"--{kind}-percent", type=nonnegative, default=percent, help=f"relative regression gate (default: {percent}%%)")
        check.add_argument(f"--{kind}-floor", type=nonnegative, default=floor, help=f"absolute regression gate in {unit} (default: {floor})")
    check.add_argument("--noise-multiplier", type=nonnegative, default=3, help="scaled MAD gate multiplier (default: 3)")
    retained = commands.add_parser("retention", help="summarize one PTY or session --per-cycle JSONL series per case")
    retained.add_argument("capture")
    retained.add_argument("--window", type=positive_int, default=4, help="cycles in first/last median windows")
    retained.set_defaults(action=retention)
    check.set_defaults(action=compare)
    args = parser.parse_args()
    try:
        return args.action(args)
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        print(f"error: {error}", file=sys.stderr)
        if isinstance(error, subprocess.CalledProcessError) and error.stderr:
            print(error.stderr, file=sys.stderr, end="")
        return 2


if __name__ == "__main__":
    sys.exit(main())
