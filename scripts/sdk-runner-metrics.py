#!/usr/bin/env python3
"""Read Linux runner counters without starting a workload or waiting to sample."""

import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import shutil
import time


ROOT = Path(__file__).resolve().parents[1]
OUTPUT = ROOT / "target/native-sdk-ci/runner.jsonl"
PHASES = ("before-cache-restore", "after-cache-restore", "before-sdk-gate", "after-sdk-gate")
LIMITS = [
    "Host counters include all work in the VM; cgroup counters include all work in each scope.",
    "Intervals include all work between snapshots, not just the named cache or SDK operation.",
    "Snapshots and interval averages miss bursts, CPU frequency changes, and hidden hypervisor contention.",
    "Zero steal or pressure does not prove an uncontended runner. Missing or reset counters are unknown, not zero.",
    "Disk counters use 512-byte sectors. Do not sum stacked devices or ancestor cgroups.",
    "CPU quotas are upper bounds, not reserved capacity; ancestor limits can be shared with other jobs.",
]


class Snapshot:
    def __init__(self):
        self.unavailable = []
        self.gauges = {}
        self.counters = {}

    def text(self, path, label):
        try:
            return Path(path).read_text().strip()
        except (OSError, UnicodeError):
            self.unavailable.append(label)
            return ""

    def pairs(self, path, label):
        result = {}
        for line in self.text(path, label).splitlines():
            fields = line.replace(":", "").split()
            if len(fields) >= 2:
                try:
                    result[fields[0]] = int(fields[1])
                except ValueError:
                    continue
        return result

    def pressure(self, directory, scope):
        for resource in ("cpu", "memory", "io"):
            path = directory / (resource if scope == "host" else resource + ".pressure")
            for line in self.text(path, f"{scope}.{resource}.pressure").splitlines():
                fields = line.split()
                for field in fields[1:]:
                    key, _, value = field.partition("=")
                    name = f"{scope}.pressure.{resource}.{fields[0]}"
                    try:
                        if key == "total":
                            self.counters[name + ".stall_us"] = int(value)
                        elif key in ("avg10", "avg60", "avg300"):
                            self.gauges[name + "." + key + "_percent"] = float(value)
                    except ValueError:
                        self.unavailable.append(name + "." + key)

    def host(self):
        for line in self.text("/proc/stat", "host.cpu").splitlines():
            fields = line.split()
            if not fields:
                continue
            if fields[0] == "cpu":
                names = ("user", "nice", "system", "idle", "iowait", "irq", "softirq", "steal")
                for name, value in zip(names, fields[1:]):
                    self.counters[f"host.cpu.{name}_ticks"] = int(value)
            elif fields[0] in ("ctxt", "processes"):
                self.counters["host." + fields[0]] = int(fields[1])
            elif fields[0] in ("procs_running", "procs_blocked"):
                self.gauges["host." + fields[0]] = int(fields[1])
        try:
            for name, value in zip(("1m", "5m", "15m"), os.getloadavg()):
                self.gauges["host.load." + name] = value
        except OSError:
            self.unavailable.append("host.load")
        memory = self.pairs("/proc/meminfo", "host.memory")
        for key in ("MemTotal", "MemAvailable", "MemFree", "Cached", "Dirty", "Writeback", "SwapTotal", "SwapFree"):
            if key in memory:
                self.gauges[f"host.memory.{key}_bytes"] = memory[key] * 1024
        vm = self.pairs("/proc/vmstat", "host.vm")
        for key in ("pgfault", "pgmajfault", "pswpin", "pswpout", "oom_kill"):
            if key in vm:
                self.counters["host.vm." + key] = vm[key]
        self.pressure(Path("/proc/pressure"), "host")
        for line in self.text("/proc/diskstats", "host.disk").splitlines():
            fields = line.split()
            if len(fields) < 14:
                continue
            name = fields[2]
            # Ignore partitions and virtual RAM disks; retain stacked devices explicitly.
            if name.startswith(("loop", "ram", "zram")) or not (Path("/sys/block") / name).exists():
                continue
            prefix = "host.disk." + name
            for key, index, scale in (("reads", 3, 1), ("read_bytes", 5, 512), ("read_ms", 6, 1),
                                      ("writes", 7, 1), ("write_bytes", 9, 512), ("write_ms", 10, 1),
                                      ("io_ms", 12, 1), ("weighted_io_ms", 13, 1)):
                self.counters[prefix + "." + key] = int(fields[index]) * scale
            self.gauges[prefix + ".in_flight"] = int(fields[11])
        try:
            usage = shutil.disk_usage(ROOT)
            for key in ("total", "used", "free"):
                self.gauges[f"workspace.disk.{key}_bytes"] = getattr(usage, key)
        except OSError:
            self.unavailable.append("workspace.disk.capacity")

    def cpu(self):
        info = self.text("/proc/cpuinfo", "cpu.identity")
        identity = {}
        for key in ("vendor_id", "model name", "CPU implementer", "CPU part"):
            values = sorted({line.partition(":")[2].strip() for line in info.splitlines()
                             if line.partition(":")[0].strip() == key})
            if values:
                identity[key] = values
        identity["logical_cpus"] = os.cpu_count()
        try:
            identity["affinity_cpus"] = len(os.sched_getaffinity(0))
        except (AttributeError, OSError):
            self.unavailable.append("cpu.affinity")
        try:
            identity["clock_ticks_per_second"] = os.sysconf("SC_CLK_TCK")
        except (ValueError, OSError):
            self.unavailable.append("cpu.clock_ticks")
        return identity

    def cgroup(self):
        membership = self.text("/proc/self/cgroup", "cgroup.membership")
        relative = next((line[3:] for line in membership.splitlines() if line.startswith("0::")), None)
        if relative is None:
            self.unavailable.append("cgroup.v2 (v1 counters are not collected)")
            return None
        unescape = lambda value: re.sub(r"\\([0-7]{3})", lambda match: chr(int(match[1], 8)), value)
        for line in self.text("/proc/self/mountinfo", "cgroup.mount").splitlines():
            left, separator, right = line.partition(" - ")
            if not separator or right.split()[0] != "cgroup2":
                continue
            fields = left.split()
            mount = Path(unescape(fields[4]))
            root = Path(unescape(fields[3]))
            try:
                current = mount / Path(relative).relative_to(root)
            except ValueError:
                if relative != "/":
                    continue
                current = mount
            if not current.is_dir():
                continue
            try:
                stat = current.stat()
            except OSError:
                continue
            identity = {"version": 2, "device": stat.st_dev, "inode": stat.st_ino}
            quotas = []
            scope = 0
            while True:
                label = "cgroup" if scope == 0 else f"cgroup_ancestor_{scope}"
                cpu = self.pairs(current / "cpu.stat", label + ".cpu.stat")
                for key, value in cpu.items():
                    self.counters[label + ".cpu." + key] = value
                quota = self.text(current / "cpu.max", label + ".cpu.max").split()
                if len(quota) == 2 and quota[0] != "max":
                    try:
                        capacity = int(quota[0]) / int(quota[1])
                        self.gauges[label + ".cpu.quota_cores"] = capacity
                        quotas.append(capacity)
                    except (ValueError, ZeroDivisionError):
                        self.unavailable.append(label + ".cpu.quota")
                if scope == 0:
                    identity["cpuset_cpus_effective"] = self.text(current / "cpuset.cpus.effective", "cgroup.cpuset") or None
                    self.cgroup_resources(current)
                if current == mount:
                    break
                current = current.parent
                scope += 1
            identity["quota_cores_upper_bound"] = min(quotas) if quotas else None
            identity["ancestor_scopes"] = scope
            return identity
        self.unavailable.append("cgroup.v2.mount_resolution")
        return None

    def cgroup_resources(self, directory):
        for file in ("memory.current", "memory.peak", "memory.max", "memory.swap.current", "memory.swap.max"):
            value = self.text(directory / file, "cgroup." + file)
            if value.isdecimal():
                self.gauges["cgroup." + file + "_bytes"] = int(value)
            elif value == "max":
                self.gauges["cgroup." + file + "_bytes"] = None
        for key, value in self.pairs(directory / "memory.events", "cgroup.memory.events").items():
            self.counters["cgroup.memory.events." + key] = value
        memory = self.pairs(directory / "memory.stat", "cgroup.memory.stat")
        for key in ("anon", "file", "kernel", "file_dirty", "file_writeback"):
            if key in memory:
                self.gauges["cgroup.memory." + key + "_bytes"] = memory[key]
        for key in ("pgfault", "pgmajfault", "pgscan", "pgsteal"):
            if key in memory:
                self.counters["cgroup.memory." + key] = memory[key]
        for line in self.text(directory / "io.stat", "cgroup.io.stat").splitlines():
            fields = line.split()
            for field in fields[1:]:
                key, _, value = field.partition("=")
                if value.isdecimal():
                    self.counters[f"cgroup.io.{fields[0]}.{key}"] = int(value)
        self.pressure(directory, "cgroup")


def interval(previous, record):
    elapsed = record["monotonic_seconds"] - previous["monotonic_seconds"]
    if elapsed <= 0 or not record["boot_id"] or record["boot_id"] != previous.get("boot_id"):
        return None
    same_cgroup = record["cgroup"] == previous.get("cgroup")
    deltas = {}
    reset = []
    for key, value in record["counters"].items():
        if key.startswith("cgroup") and not same_cgroup:
            continue
        before = previous.get("counters", {}).get(key)
        if before is not None:
            if value >= before:
                deltas[key] = value - before
            else:
                reset.append(key)
    result = {"from_phase": previous["phase"], "elapsed_seconds": elapsed, "deltas": deltas,
              "rates_per_second": {key: value / elapsed for key, value in deltas.items()},
              "reset_counters": reset, "cgroup_comparable": same_cgroup}
    result["gauge_changes"] = {
        key: value - previous["gauges"][key]
        for key, value in record["gauges"].items()
        if (key.startswith(("host.memory.", "workspace.disk.", "cgroup.memory."))
            and (not key.startswith("cgroup.") or same_cgroup)
            and isinstance(value, (int, float))
            and isinstance(previous.get("gauges", {}).get(key), (int, float)))
    }
    ticks = {key: value for key, value in deltas.items() if key.startswith("host.cpu.")}
    total = sum(ticks.values())
    if total and len(ticks) == 8:
        idle = ticks.get("host.cpu.idle_ticks", 0)
        iowait = ticks.get("host.cpu.iowait_ticks", 0)
        steal = ticks.get("host.cpu.steal_ticks", 0)
        result.update(cpu_busy_percent=100 * (total - idle - iowait - steal) / total,
                      cpu_iowait_percent=100 * iowait / total, cpu_steal_percent=100 * steal / total)
    result["pressure_stall_percent"] = {key: 100 * value / (elapsed * 1_000_000)
                                        for key, value in deltas.items() if key.endswith(".stall_us")}
    result["throttled_period_percent"] = {}
    for key, periods in deltas.items():
        if key.endswith(".cpu.nr_periods") and periods:
            scope = key.removesuffix(".cpu.nr_periods")
            throttled = deltas.get(scope + ".cpu.nr_throttled")
            if throttled is not None:
                result["throttled_period_percent"][scope] = 100 * throttled / periods
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("phase", choices=PHASES)
    args = parser.parse_args()
    snapshot = Snapshot()
    record = {"schema_version": 1, "phase": args.phase,
              "timestamp_utc": datetime.now(timezone.utc).isoformat(),
              "monotonic_seconds": time.monotonic(),
              "boot_id": snapshot.text("/proc/sys/kernel/random/boot_id", "host.boot_id"),
              "cpu": snapshot.cpu()}
    snapshot.host()
    record["cgroup"] = snapshot.cgroup()
    record.update(gauges=snapshot.gauges, counters=snapshot.counters)
    record["collection_seconds"] = time.monotonic() - record["monotonic_seconds"]
    previous = None
    if args.phase != PHASES[0]:
        try:
            with OUTPUT.open() as stream:
                for line in stream:
                    try:
                        previous = json.loads(line)
                    except json.JSONDecodeError:
                        snapshot.unavailable.append("previous_record.invalid_json")
        except OSError:
            snapshot.unavailable.append("previous_record")
    record["interval"] = None
    if previous and previous.get("schema_version") == 1:
        record["interval"] = interval(previous, record)
    record["unavailable"] = sorted(set(snapshot.unavailable))
    record["interpretation_limits"] = LIMITS
    OUTPUT.parent.mkdir(parents=True, exist_ok=True)
    with OUTPUT.open("a") as stream:
        stream.write(json.dumps(record, separators=(",", ":"), allow_nan=False) + "\n")
    cpu = record["cpu"]
    models = cpu.get("model name", cpu.get("CPU part", ["unknown CPU"]))
    quota = record["cgroup"]["quota_cores_upper_bound"] if record["cgroup"] else None
    print(f"RUNNER {args.phase}: {', '.join(models)}; logical={cpu['logical_cpus']} "
          f"affinity={cpu.get('affinity_cpus', 'unknown')} quota_cores={quota if quota is not None else 'unknown/unlimited'}")
    data = record["interval"]
    if data:
        summary = [f"{data['from_phase']} -> {args.phase}: {data['elapsed_seconds']:.3f}s"]
        for key in ("cpu_busy_percent", "cpu_iowait_percent", "cpu_steal_percent"):
            if key in data:
                summary.append(f"{key}={data[key]:.2f}")
        for scope, value in data["throttled_period_percent"].items():
            summary.append(f"{scope}_throttled_periods={value:.2f}%")
        for key, value in data["pressure_stall_percent"].items():
            if value:
                summary.append(f"{key}={value:.2f}%")
        print("RUNNER interval: " + "; ".join(summary))
    memory = []
    for key in ("host.memory.MemAvailable_bytes", "cgroup.memory.current_bytes", "cgroup.memory.peak_bytes"):
        value = record["gauges"].get(key)
        if value is not None:
            memory.append(f"{key.removesuffix('_bytes')}={value / 1048576:.1f}MiB")
    if memory:
        print("RUNNER memory: " + "; ".join(memory))
    print(f"RUNNER evidence: target/native-sdk-ci/runner.jsonl; unavailable={len(record['unavailable'])}; "
          "host/shared-scope averages, not proof of cause; see interpretation_limits")


if __name__ == "__main__":
    main()
