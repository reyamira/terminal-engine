#!/usr/bin/env python3
"""Run bounded PTY lifecycle workloads and check released-owner resource budgets.

Build pty_scale with --release --locked --features shared-io first. Example:
  python3 scripts/pty-endurance.py --binary target/graphics/release/examples/pty_scale
  python3 scripts/pty-endurance.py --sessions 64 256 --cycles 100 --timeout 300 --output endurance.jsonl

Nothing runs automatically in CI. Each case keeps one engine process alive across
warmup and measured cycles. Each cycle creates three batches: slow consumers with
byte-exact drain and normal exit, cancellation with full output and pending input
spools, and cancellation before first service. Removal and scheduler drop both run.
Linux pidfds prove direct-child exit; waitpid proves reaping. A Linux subreaper
catches orphan descendants after each engine process exits, including failures.
The runner kills and reaps those orphans, but always reports their presence as failure.

FD/thread budgets compare released owners against warmed state, not process exit.
PTY descriptors compare against initial state. RSS/VM/glibc in-use budgets are
untrimmed high-water growth limits, not proof that every allocation is reclaimed.
Persistent shard reactors and allocator caches can survive warmup intentionally.
This does not test recovery from killing the engine or contain escaped descendants.
"""

import argparse
import contextlib
import ctypes
import hashlib
import json
import math
import os
import platform
import select
import signal
import subprocess
import sys
import time
from pathlib import Path


def positive(value):
    result = int(value)
    if result < 1:
        raise argparse.ArgumentTypeError("must be positive")
    return result


def nonnegative(value):
    result = int(value)
    if result < 0:
        raise argparse.ArgumentTypeError("must be nonnegative")
    return result


def enable_subreaper():
    if sys.platform != "linux" or not hasattr(os, "pidfd_open") or not hasattr(signal, "pidfd_send_signal"):
        raise ValueError("PTY endurance requires Linux and Python pidfd support")
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(36, 1, 0, 0, 0) != 0:  # PR_SET_CHILD_SUBREAPER, scoped to this runner.
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))


def reap_orphans():
    """Return every adopted PID, even zombies. Never signal an unpinned identity."""
    adopted = []
    deadline = time.monotonic() + 5
    children_path = Path(f"/proc/self/task/{os.getpid()}/children")
    while children := children_path.read_text().split():
        for raw_pid in children:
            pid = int(raw_pid)
            adopted.append(pid)
            with contextlib.closing(os.fdopen(os.pidfd_open(pid), "rb", buffering=0)) as monitor:
                signal.pidfd_send_signal(monitor.fileno(), signal.SIGKILL)
                poller = select.poll()
                poller.register(monitor.fileno(), select.POLLIN)
                left_ms = math.ceil(max(0, deadline - time.monotonic()) * 1000)
                if not poller.poll(left_ms):
                    raise RuntimeError("an adopted workload child did not exit after SIGKILL")
                os.waitid(os.P_PIDFD, monitor.fileno(), os.WEXITED)
        if time.monotonic() >= deadline:
            raise RuntimeError("workload descendants exceeded the cleanup deadline")
    return adopted


def run_case(command, environment, timeout):
    process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=environment)
    try:
        stdout, stderr = process.communicate(timeout=timeout)
    finally:
        # Also cover timeout and operator cancellation. Children have their own
        # sessions, so killing the engine's numeric process group is insufficient.
        if process.poll() is None:
            process.kill()
            process.wait(timeout=5)
        adopted = reap_orphans()
    if adopted:
        raise RuntimeError(f"engine left {len(adopted)} orphan descendants; runner killed and reaped them")
    if process.returncode != 0:
        raise RuntimeError(f"pty_scale exited {process.returncode}: {stderr.strip()}")
    return stdout


def check_record(record, args, backend, count, cycle):
    if not isinstance(record, dict):
        raise ValueError("expected an endurance JSON object")
    for key, value in record.items():
        if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value):
            raise ValueError(f"invalid numeric endurance field: {key}")
        if value < 0 and not (key == "backend" and value == -1):
            raise ValueError(f"negative endurance field: {key}")
    expected = {
        "endurance_schema_version": 1,
        "backend": {"default": -1, "dedicated": 0, "sharded": 6}[backend],
        "sessions": count,
        "endurance_cycle": cycle,
        "endurance_cycles": args.cycles,
        "warmups": args.warmups,
        "pause_ms": args.pause_ms,
        "malloc_trim": 0,
        "created_sessions": count * 3,
        "reaped_sessions": count * 3,
        "slow_bytes": count * 65536,
        "slow_backpressured_sessions": count,
        "cancel_backpressured_sessions": count,
        "cancel_input_bytes": count * 131072,
        "output_limit_bytes": 4096,
    }
    for key, value in expected.items():
        if record.get(key) != value:
            raise ValueError(f"unexpected {key}: expected {value}, got {record.get(key)}")
    failures = []
    for phase in ("baseline", "final"):
        if record[f"{phase}_children"] != 0:
            failures.append(f"{phase} retains direct children")
        if record[f"{phase}_pty_fds"] != record["initial_pty_fds"]:
            failures.append(f"{phase} retains PTY descriptors")
    budgets = {
        "fds": args.max_fd_growth,
        "threads": args.max_thread_growth,
        "rss_kib": args.max_rss_growth_kib,
        "vm_kib": args.max_vm_growth_kib,
    }
    if "baseline_malloc_in_use_kib" in record:
        budgets["malloc_in_use_kib"] = args.max_malloc_growth_kib
    for resource, maximum in budgets.items():
        growth = record[f"final_{resource}"] - record[f"baseline_{resource}"]
        if growth > maximum:
            failures.append(f"{resource} retained growth {growth:g} exceeds {maximum:g}")
    return failures


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--binary", default="target/graphics/release/examples/pty_scale")
    parser.add_argument("--backend", choices=("default", "dedicated", "sharded"), action="append")
    parser.add_argument("--sessions", type=positive, nargs="+", default=[8])
    parser.add_argument("--cycles", type=positive, default=10)
    parser.add_argument("--warmups", type=positive, default=2)
    parser.add_argument("--pause-ms", type=positive, default=2)
    parser.add_argument("--shards", type=positive, default=2)
    parser.add_argument("--timeout", type=positive, default=60, help="whole-process deadline per case, seconds")
    parser.add_argument("--max-fd-growth", type=nonnegative, default=0)
    parser.add_argument("--max-thread-growth", type=nonnegative, default=0)
    parser.add_argument("--max-rss-growth-kib", type=nonnegative, default=32768)
    parser.add_argument("--max-vm-growth-kib", type=nonnegative, default=65536)
    parser.add_argument("--max-malloc-growth-kib", type=nonnegative, default=2048)
    parser.add_argument("--output", help="exclusive JSONL output file; otherwise stdout")
    args = parser.parse_args()
    if args.pause_ms > 1000 or args.shards > 64:
        parser.error("pause milliseconds must be at most 1000; shards must be at most 64")
    binary = str(Path(args.binary).resolve(strict=True))
    enable_subreaper()
    environment = dict(os.environ, PTY_SCALE_CYCLES=str(args.cycles), PTY_ENDURANCE_WARMUPS=str(args.warmups),
                       PTY_ENDURANCE_PAUSE_MS=str(args.pause_ms), PERF_MALLOC_TRIM="0")
    with open(binary, "rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    context = {
        "host": platform.node(), "system": platform.system(), "release": platform.release(),
        "machine": platform.machine(), "binary": binary,
        "binary_sha256": digest,
        "cpus": os.cpu_count(),
        "allocator_environment": {key: environment[key] for key in
                                  ("LD_PRELOAD", "GLIBC_TUNABLES", "MALLOC_ARENA_MAX", "MALLOC_CONF") if key in environment},
        "budgets": {key: value for key, value in vars(args).items() if key.startswith("max_")},
    }
    if hasattr(os, "sched_getaffinity"):
        context["cpu_affinity"] = sorted(os.sched_getaffinity(0))
    failures = []
    output = open(args.output, "x", encoding="utf-8") if args.output else contextlib.nullcontext(sys.stdout)
    with output as stream:
        for backend in args.backend or ("dedicated", "sharded"):
            for count in args.sessions:
                command = [binary, "--endurance", backend, str(count)]
                if backend != "dedicated":
                    command.append(str(args.shards))
                stdout = run_case(command, environment, args.timeout)
                records = [json.loads(line) for line in stdout.splitlines()]
                if len(records) != args.cycles:
                    raise ValueError("pty_scale returned a different endurance cycle count")
                for cycle, record in enumerate(records):
                    case_failures = check_record(record, args, backend, count, cycle)
                    failures.extend(f"{backend}/{count}/cycle {cycle}: {failure}" for failure in case_failures)
                    record["_endurance_context"] = dict(context, shards=args.shards if backend != "dedicated" else 0)
                    stream.write(json.dumps(record, sort_keys=True, allow_nan=False) + "\n")
                    stream.flush()
                print(f"Checked {backend}: {count} sessions x {args.cycles} cycles; no orphan descendants", file=sys.stderr)
    with open(binary, "rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != digest:
            raise ValueError("binary changed during endurance capture; discard this output")
    for failure in failures:
        print(f"FAIL: {failure}", file=sys.stderr)
    return int(bool(failures))


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except KeyboardInterrupt:
        raise SystemExit(130)
    except (OSError, ValueError, RuntimeError, KeyError, subprocess.SubprocessError) as error:
        print(f"PTY endurance: {error}", file=sys.stderr)
        raise SystemExit(1)
