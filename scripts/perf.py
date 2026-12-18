#!/usr/bin/env python3
"""Capture real release workloads and compare repeated measurements, without builds.

Examples (use the same release profile, features and idle host for both captures):
  scripts/perf.py record --workload session --label release,recording --output before.jsonl -- target/graphics/release/examples/session_perf 2 64 4
  scripts/perf.py record --workload remote --label release --output remote.jsonl -- target/graphics/release/examples/remote_perf --quick
  scripts/perf.py record --workload rendering --label release,render-cpu --output render.jsonl -- target/graphics/release/examples/render_scale cpu scale
  scripts/perf.py compare before.jsonl after.jsonl

Use import to normalize existing stdout files. Imported files have unrecorded host
context; do not mix them with fresh captures. For old rendering scale stdout, set
--render-backend cpu|gpu when importing. The json workload accepts flat JSONL:
declare inputs with --identity FIELD and outputs with --metric FIELD:UNIT:lower|higher
(units: us, ms, kib, mib_s, bytes, count). Existing command output stays unchanged.
Relative comparisons are advisory unless --fail-on-regression is explicit. A signal
needs relative/absolute floors and a scaled MAD margin. Explicit --budget limits
check every candidate run without noise allowances; breaches exit 1. Use
--release-comparison to reject absent provenance and identical binaries.
Rerun flagged cases in isolation. Exit 2 means invalid/incomparable data.
"""

import argparse
import hashlib
import json
import math
import os
import platform
import re
import statistics
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

from perf_budget import check_budgets, comparison_options, release_pair

UNITS = {"us": 100, "ms": 0.1, "kib": 1024, "mib_s": 1, "bytes": 1024, "count": 1}


def number(value, source):
    if (
        isinstance(value, bool)
        or not isinstance(value, (int, float))
        or not math.isfinite(value)
        or value < 0
    ):
        raise ValueError(f"{source}: expected a finite nonnegative number")
    return value


def measurement(value, unit="us", direction="lower"):
    return {"value": number(value, "metric"), "unit": unit, "direction": direction}


def flat_records(text, args):
    records = []
    for line in text.splitlines():
        if not line.strip():
            continue
        raw = json.loads(line)
        if not isinstance(raw, dict):
            raise ValueError("expected flat JSON objects")
        metrics = {}
        if args.workload == "session":
            if raw.get("schema_version") != 1:
                raise ValueError("unsupported session schema_version")
            for key, value in raw.items():
                number(value, key)
                if key.endswith("_us"):
                    metrics[key] = measurement(value)
                elif key.endswith("_kib"):
                    metrics[key] = measurement(value, "kib")
                elif key.endswith(("_threads", "_fds")):
                    metrics[key] = measurement(value, "count")
            # Unknown inputs separate cases instead of silently merging workloads.
            # Journal sizes vary with timestamps; context switches are diagnostic.
            identity = {
                key: value
                for key, value in raw.items()
                if key not in metrics
                and key != "journal_bytes"
                and not key.endswith(("_journal_bytes", "_context_switches"))
            }
            if not (
                {"cycles", "lines", "views"} <= identity.keys()
                or raw.get("journal_comparison") == 1
            ):
                raise ValueError("missing session workload identity")
        else:
            identity = {key: raw[key] for key in args.identity}
        for field, unit, direction in args.metric:
            metrics[field] = measurement(raw[field], unit, direction)
        for field in args.identity:
            identity[field] = raw[field]
        if not metrics:
            raise ValueError("no measured outputs; json workloads require --metric")
        diagnostics = {
            key: value
            for key, value in raw.items()
            if key not in metrics and key not in identity
        }
        records.append(
            {"identity": identity, "metrics": metrics, "diagnostics": diagnostics}
        )
    return records


def remote_records(text, args):
    # Direct mode has one phase and proves delivery again after reconnect.
    phases = re.findall(
        r"phase=(\S+) samples=(\d+) echo_median_us=(\d+) echo_p95_us=(\d+) echo_p99_us=(\d+) echo_max_us=(\d+)",
        text,
    )
    bulk = re.search(r"bulk_bytes=(\d+) echo_MiB_per_s=([\d.]+)", text)
    reconnect = re.search(r"reattach_and_sync_us=(\d+)", text)
    if (
        len(phases) != 1
        or phases[0][0] != "direct"
        or not bulk
        or not reconnect
        or "receipt_after_reconnect=delivered no_input_replay=true" not in text
    ):
        raise ValueError(
            "expected complete local remote_perf output (not --route-change)"
        )
    phase, samples, *latencies = phases[0]
    metrics = {
        f"echo_{name}_us": measurement(int(value))
        for name, value in zip(("median", "p95", "p99", "max"), latencies)
    }
    metrics["echo_mib_s"] = measurement(float(bulk[2]), "mib_s", "higher")
    metrics["reattach_and_sync_us"] = measurement(int(reconnect[1]))
    for label, name, unit in (
        ("VmRSS", "rss_kib", "kib"),
        ("VmHWM", "peak_rss_kib", "kib"),
        ("Threads", "threads", "count"),
    ):
        match = re.search(rf"^{label}:\s+(\d+)", text, re.MULTILINE)
        if match:
            metrics[name] = measurement(int(match[1]), unit)
    return [
        {
            "identity": {
                "phase": phase,
                "samples": int(samples),
                "bulk_bytes": int(bulk[1]),
            },
            "metrics": metrics,
        }
    ]


def rendering_records(text, args):
    records = []
    for match in re.finditer(
        r"^(\w+) (\d+)x(\d+) panes=(\d+) rounds=(\d+) median_batch_us draw_or_submit=(\d+) total=(\d+) p95=(\d+)$",
        text,
        re.MULTILINE,
    ):
        work, width, height, panes, rounds, draw, total, p95 = match.groups()
        records.append(
            {
                "identity": {
                    "case": work,
                    "width": int(width),
                    "height": int(height),
                    "panes": int(panes),
                    "rounds": int(rounds),
                    "boundary": "blocking_rgba_readback",
                },
                "metrics": {
                    "draw_or_submit_us": measurement(int(draw)),
                    "total_us": measurement(int(total)),
                    "p95_us": measurement(int(p95)),
                },
            }
        )
    if records:
        if len(records) != 4:
            raise ValueError("incomplete render_scale scale output")
        if args.render_backend is None:
            raise ValueError(
                "scale stdout has no backend; import requires --render-backend cpu|gpu"
            )
        for record in records:
            record["identity"]["backend"] = args.render_backend
        return records
    cell = re.search(r"gpu=(true|false) cell=(\d+)x(\d+)", text)
    startup = re.search(
        r"us init=(\d+) first_draw=(\d+) first_with_readback=(\d+) png=(\d+)", text
    )
    timings = re.findall(
        r"^(unchanged|one_row|full_grid) median_us draw_or_submit=(\d+) copy_or_wait=(\d+) total=(\d+)$",
        text,
        re.MULTILINE,
    )
    image = re.search(r"^image_us=(\d+)$", text, re.MULTILINE)
    if not cell or not startup or len(timings) != 3 or not image:
        raise ValueError("expected complete render_scale output (not fidelity)")
    metrics = {
        f"{name}_us": measurement(int(value))
        for name, value in zip(
            ("init", "first_draw", "first_with_readback", "png"), startup.groups()
        )
    }
    metrics["image_us"] = measurement(int(image[1]))
    for case, draw, copy, total in timings:
        for name, value in (
            ("draw_or_submit", draw),
            ("copy_or_wait", copy),
            ("total", total),
        ):
            metrics[f"{case}_{name}_us"] = measurement(int(value))
    for stage, value in re.findall(
        r"^(single|four) VmRSS:\s+(\d+)", text, re.MULTILINE
    ):
        metrics[f"{stage}_rss_kib"] = measurement(int(value), "kib")
    return [
        {
            "identity": {
                "gpu": cell[1] == "true",
                "cell_width": int(cell[2]),
                "cell_height": int(cell[3]),
                "boundary": "blocking_rgba_readback",
            },
            "metrics": metrics,
        }
    ]


def normalize(text, args):
    parser = {
        "session": flat_records,
        "json": flat_records,
        "remote": remote_records,
        "rendering": rendering_records,
    }[args.workload]
    records = parser(text, args)
    if not records:
        raise ValueError("command produced no measurements")
    keys = [json.dumps(record["identity"], sort_keys=True) for record in records]
    if len(set(keys)) != len(keys):
        raise ValueError("duplicate cases in one run; supply missing --identity fields")
    return records


def host_context():
    context = {
        "host": platform.node(),
        "system": platform.system(),
        "release": platform.release(),
        "machine": platform.machine(),
        "cpus": os.cpu_count(),
    }
    if hasattr(os, "sched_getaffinity"):
        context["cpu_affinity"] = sorted(os.sched_getaffinity(0))
    cpuinfo = Path("/proc/cpuinfo")
    if cpuinfo.exists():
        context["cpu"] = next(
            (
                line.split(":", 1)[1].strip()
                for line in cpuinfo.read_text().splitlines()
                if line.startswith("model name")
            ),
            "unknown",
        )
    context["environment"] = {
        key: value
        for key, value in os.environ.items()
        if key.startswith(("MALLOC_", "PERF_", "WGPU_", "VK_", "MESA_", "LIBGL_"))
        or key
        in (
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "GLIBC_TUNABLES",
            "DRI_PRIME",
            "RUSTFLAGS",
            "FONTCONFIG_FILE",
            "FONTCONFIG_PATH",
        )
    }
    return context


def save_run(output, records, args, context, run, command=None, digest=None):
    for record in records:
        record.update(
            schema_version=1,
            workload=args.workload,
            label=args.label,
            context=context,
            run=run,
        )
        record["selection"] = {"identity": args.identity, "metric": args.metric}
        if command:
            record["command"] = [Path(command[0]).name, *command[1:]]
            record["binary_sha256"] = digest
        output.write(json.dumps(record, sort_keys=True, allow_nan=False) + "\n")
    output.flush()


def capture(args):
    command = args.argv
    if command[:1] == ["--"]:
        command = command[1:]
    if not command:
        raise ValueError("record requires -- COMMAND [ARGS...]")
    command[0] = str(Path(command[0]).resolve(strict=True))
    if (
        args.workload == "rendering"
        and len(command) > 1
        and command[1] in ("cpu", "gpu")
    ):
        if args.render_backend not in (None, command[1]):
            raise ValueError("--render-backend differs from command backend")
        args.render_backend = command[1]
    with open(command[0], "rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    context = host_context()
    with open(args.output, "x", encoding="utf-8") as output:
        for run in range(args.warmups + args.runs):
            result = subprocess.run(
                command,
                check=True,
                capture_output=True,
                text=True,
                timeout=args.timeout,
            )
            records = normalize(result.stdout, args)
            if run >= args.warmups:
                save_run(
                    output, records, args, context, run - args.warmups, command, digest
                )
    with open(command[0], "rb") as binary:
        if hashlib.file_digest(binary, "sha256").hexdigest() != digest:
            raise ValueError("binary changed during capture; discard this output")
    print(
        f"Recorded {args.runs} runs of {args.workload} in {args.output}",
        file=sys.stderr,
    )
    return 0


def import_data(args):
    with open(args.output, "x", encoding="utf-8") as output:
        for run, path in enumerate(args.input):
            save_run(output, normalize(Path(path).read_text(), args), args, None, run)
    return 0


def read_cases(path):
    cases = defaultdict(list)
    with open(path, encoding="utf-8") as stream:
        for line in stream:
            record = json.loads(line)
            if (
                not isinstance(record, dict)
                or record.get("schema_version") != 1
                or not isinstance(record.get("identity"), dict)
                or not isinstance(record.get("metrics"), dict)
                or not record["metrics"]
            ):
                raise ValueError(f"{path}: invalid capture; use record or import")
            run = record["run"]
            if isinstance(run, bool) or not isinstance(run, int) or run < 0:
                raise ValueError(f"{path}: run must be a nonnegative integer")
            for name, metric in record["metrics"].items():
                if not isinstance(metric, dict):
                    raise ValueError(f"{path}: invalid metric {name}")
                number(metric["value"], name)
                if metric["unit"] not in UNITS or metric["direction"] not in (
                    "lower",
                    "higher",
                ):
                    raise ValueError(f"{path}: invalid metric unit or direction")
            identity = {
                key: record.get(key)
                for key in (
                    "schema_version",
                    "workload",
                    "label",
                    "context",
                    "command",
                    "selection",
                    "identity",
                )
            }
            key = json.dumps(identity, sort_keys=True)
            if any(previous["run"] == record["run"] for previous in cases[key]):
                raise ValueError(
                    f"{path}: duplicate run for one case; use independent command runs"
                )
            cases[key].append(record)
    if not cases:
        raise ValueError(f"{path}: no measurements")
    return cases


def median_noise(values):
    median = statistics.median(values)
    return median, 1.4826 * statistics.median(abs(value - median) for value in values)


def compare(args):
    baseline, candidate = read_cases(args.baseline), read_cases(args.candidate)
    if baseline.keys() != candidate.keys():
        raise ValueError(
            "case, command, label or host mismatch; compare the same complete workloads"
        )
    signals = 0
    budget_failures = 0
    for key in sorted(baseline):
        before, after = baseline[key], candidate[key]
        identity = json.loads(key)
        case = identity["identity"]
        if min(len(before), len(after)) < args.min_runs:
            raise ValueError(
                f"{case}: need at least {args.min_runs} independent runs in each capture"
            )
        if args.release_comparison:
            release_pair(before, after)
        shape = lambda record: {
            name: (metric["unit"], metric["direction"])
            for name, metric in record["metrics"].items()
        }
        candidate_shape = shape(after[0])
        budget_fields = {name for name, _ in args.budget}
        if any(shape(record) != candidate_shape for record in after) or any(
            any(candidate_shape.get(name) != spec for name, spec in shape(record).items())
            or candidate_shape.keys() - record["metrics"].keys() - budget_fields
            for record in before
        ):
            raise ValueError(f"{case}: metric sets, units or directions differ")
        expected = {
            name: spec for name, spec in candidate_shape.items()
            if all(name in record["metrics"] for record in before)
        }
        print(
            f"Case {identity['workload']}: {json.dumps(case, sort_keys=True)}; runs={len(before)}/{len(after)}"
        )
        budget_failures += check_budgets(
            {
                name: (
                    (max if direction == "lower" else min)(
                        record["metrics"][name]["value"] for record in after
                    ),
                    direction,
                )
                for name, (_, direction) in candidate_shape.items()
            },
            args.budget,
        )
        for name, (unit, direction) in sorted(expected.items()):
            old, old_noise = median_noise(
                [record["metrics"][name]["value"] for record in before]
            )
            new, new_noise = median_noise(
                [record["metrics"][name]["value"] for record in after]
            )
            worse = new - old if direction == "lower" else old - new
            margin = max(
                old * args.percent / 100,
                args.floor.get(unit, UNITS[unit]),
                args.noise_multiplier * max(old_noise, new_noise),
            )
            signal = worse > margin
            signals += signal
            if signal or args.details:
                print(
                    f"  {'REVIEW' if signal else 'ok'} {name}: {old:.3f} -> {new:.3f} {unit}; worse={worse:.3f}, margin={margin:.3f}"
                )
    print(
        f"Compared {len(baseline)} cases; {signals} advisory regression signals; {budget_failures} budget failures. Rerun flagged cases in isolation."
    )
    return int(bool(budget_failures) or (bool(signals) and args.fail_on_regression))


def positive(value):
    number = int(value)
    if number < 1:
        raise argparse.ArgumentTypeError("must be positive")
    return number


def nonnegative(value):
    number = float(value)
    if not math.isfinite(number) or number < 0:
        raise argparse.ArgumentTypeError("must be finite and nonnegative")
    return number


def metric_spec(value):
    parts = value.split(":")
    if (
        len(parts) != 3
        or not parts[0]
        or parts[1] not in UNITS
        or parts[2] not in ("lower", "higher")
    ):
        raise argparse.ArgumentTypeError("expected FIELD:UNIT:lower|higher")
    return parts


def floor_spec(value):
    try:
        unit, value = value.split(":")
        if unit not in UNITS:
            raise ValueError()
        return unit, nonnegative(value)
    except (ValueError, argparse.ArgumentTypeError):
        raise argparse.ArgumentTypeError("expected UNIT:NONNEGATIVE_VALUE") from None


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    commands = parser.add_subparsers(required=True)
    for name, action in (("record", capture), ("import", import_data)):
        command = commands.add_parser(
            name,
            help=(
                "capture an existing command"
                if name == "record"
                else "normalize existing workload stdout files"
            ),
        )
        command.add_argument(
            "--workload",
            required=True,
            choices=("session", "remote", "rendering", "json"),
        )
        command.add_argument(
            "--label",
            required=True,
            help="comparable build profile, features and workload environment",
        )
        command.add_argument(
            "--output", required=True, help="new JSONL path; must not exist"
        )
        command.add_argument(
            "--identity",
            action="append",
            default=[],
            help="flat JSON input field; repeat for each workload input",
        )
        command.add_argument(
            "--metric",
            action="append",
            type=metric_spec,
            default=[],
            help="flat JSON output FIELD:UNIT:lower|higher",
        )
        command.add_argument(
            "--render-backend",
            choices=("cpu", "gpu"),
            help="required for importing old scale stdout; record infers it from command",
        )
        if name == "record":
            command.add_argument("--runs", type=positive, default=5)
            command.add_argument("--warmups", type=int, choices=range(101), default=1)
            command.add_argument("--timeout", type=positive, default=30)
            command.add_argument("argv", nargs=argparse.REMAINDER)
        else:
            command.add_argument(
                "input",
                nargs="+",
                help="one complete stdout file per independent process run",
            )
        command.set_defaults(action=action)
    check = commands.add_parser(
        "compare", help="advisory comparison of matching normalized captures"
    )
    check.add_argument("baseline")
    check.add_argument("candidate")
    check.add_argument("--min-runs", type=positive, default=3)
    check.add_argument("--percent", type=nonnegative, default=20)
    check.add_argument("--noise-multiplier", type=nonnegative, default=3)
    check.add_argument(
        "--floor",
        action="append",
        type=floor_spec,
        default=[],
        help="override absolute floor UNIT:VALUE; repeat by unit",
    )
    check.add_argument("--details", action="store_true")
    check.add_argument(
        "--fail-on-regression",
        action="store_true",
        help="opt in to exit 1 for review signals; default is advisory exit 0",
    )
    comparison_options(check)
    check.set_defaults(action=compare)
    args = parser.parse_args()
    if hasattr(args, "floor"):
        args.floor = dict(args.floor)
    try:
        return args.action(args)
    except (
        OSError,
        ValueError,
        KeyError,
        TypeError,
        subprocess.SubprocessError,
    ) as error:
        print(f"error: {error}", file=sys.stderr)
        if isinstance(error, subprocess.CalledProcessError) and error.stderr:
            print(error.stderr, file=sys.stderr, end="")
        return 2


if __name__ == "__main__":
    sys.exit(main())
