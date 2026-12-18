# Performance and scaled endurance

The PTY and session commands below do not measure GPU rendering or remote network transport.

## Stabilization reference workloads

Use these as local investigation thresholds, not portable guarantees.
The reference host used a Ryzen 9950X3D, RX 9070 XT, Linux x86-64 and release builds.
Repeat a flagged case in isolation before attributing a regression to the engine.

| Workload | Observed | Investigate above |
|---|---:|---:|
| PTY single probe, 1–64 sessions, p99 | 88–106 µs | 250 µs |
| Idle CPU per 100 ms | 6–28 µs | 100 µs |
| Automation after input, p99 | 53–73 µs | 150 µs |
| Local QUIC echo, p99 | 232–383 µs | 750 µs |
| Local reattach and sync | 0.83–1.07 ms | 2 ms |
| CPU full grid, 800×528, median | 1.09 ms | 2 ms |
| WGPU direct, four 800×456 views, highest sampled p95 | 1.10 ms | 2 ms |
| EGL direct, same workload | 3.15 ms | 4 ms |
| Python revision call, median | 4.61 µs | 10 µs |

GPU samples used seven frames after two warmups. They exclude pixel readback.
Network results use loopback, not WAN. Storage results depend on filesystem and sync policy.
The 256-frame journal example sizes its queue for the burst, unlike the default 128-frame queue.
Measure durable stop separately: it drained in 310–333 ms on btrfs, despite feed times near 1 ms.
Do not increase the production queue to hide a sustained write deficit.

PTY comparisons include CPU time, thread counts and descriptor counts when both records provide them.
Compare pooled workers after warmup. Stable retained workers are different from growth across repeated cycles.

## Comparing non-PTY workloads

Build both revisions with matching features. Capture each on the same idle machine, using different output files:

```sh
python3 scripts/perf.py record --workload session --label release,recording \
  --output before.jsonl -- target/graphics/release/examples/session_perf 2 64 4
python3 scripts/perf.py compare before.jsonl after.jsonl
```

See `python3 scripts/perf.py record --help` for journal, remote, rendering and custom metrics.
Use `import` only for archived output. Do not compare imported data with fresh captures.
The comparison uses medians, absolute floors and observed variation. By default, regressions are advisory.
Use `--fail-on-regression` for matched environments. Exit status 2 indicates invalid or incomparable inputs.

## On-demand fault and endurance checks

On Linux, build `pty_scale` with `shared-io` and run:

```sh
python3 scripts/pty-endurance.py --binary target/graphics/release/examples/pty_scale --sessions 4 16 --cycles 3
```

The runner tests slow readers, cancellation under pressure and cancellation before first service.
It checks child reaping and compares resource counts with warmed workers.
A bounded run does not prove long-term memory stability.

With nightly Rust and the native build inputs available, run `bash fuzz/smoke.sh 64`.
This exercises terminal input, remote messages, recording and document data, persistence and replay.
For the actual WASM runtime, build with `bash fuzz/build-wasm.sh` and run `node fuzz/wasm-smoke.mjs`.
Keep extended campaigns separate from normal push checks.

## Reproduce

Use Linux, an idle host, and the same compiler, features, CPU settings, and build profile for comparisons.

```sh
export CARGO_TARGET_DIR=$PWD/target/graphics
export GHOSTTY_SOURCE_ARCHIVE=$PWD/target/sources/ghostty.tar.gz
export GHOSTTY_ZIG_SYSTEM_DIR=$PWD/target/sources/deps
export CARGO_NET_OFFLINE=true
cargo build --release --example pty_scale --example session_perf --features recording

python3 scripts/pty-perf.py record \
  --binary target/graphics/release/examples/pty_scale \
  --output target/pty-baseline.jsonl \
  --sessions 1 4 16 64 256 --runs 3 --warmups 0

python3 scripts/pty-perf.py record \
  --binary target/graphics/release/examples/pty_scale \
  --output target/pty-endurance.jsonl \
  --sessions 16 64 --runs 1 --warmups 0 --cycles 3

for views in 1 4 64 256; do
  target/graphics/release/examples/session_perf 3 512 "$views" \
    > "target/session-views-${views}.json"
done
```

`record` creates a new file exclusively. Its default matrix covers 1, 4, 16, 64, and 256 PTYs, with both transport backends.

The comparator treats 0.3.0 captures as one cycle without explicit heap trimming.
Those captures did not record allocator overrides. Check the original environment
before comparing them with current defaults. Known overrides must match.

For a candidate capture, use a different output path. Compare matching workloads with this command:

```sh
python3 scripts/pty-perf.py compare target/pty-baseline.jsonl target/pty-candidate.jsonl
```

The comparison uses per-case medians, relative and absolute floors, and scaled median absolute deviation. These are review signals, not statistical proof.

Rerun flagged cases before changing code. Exit codes are 0 for no flagged regressions, 1 for regressions, and 2 for invalid inputs.

The runner records host, kernel, architecture, and CPU model. Record compiler, features, binary hashes, and CPU settings with each published result.

Legacy flat JSONL records have no host context. Do not mix legacy and captured records, different work amounts, or different endurance cycles.

For explicit shard limits, use `--backend sharded --shards 4`. Zero selects the adaptive limit.

For direct same-process cycles, set `PTY_SCALE_CYCLES=3` before running `pty_scale sharded 64`. Each cycle emits one JSON record.

For released-memory attribution, use glibc without a replacement `LD_PRELOAD` allocator:

```sh
python3 scripts/pty-perf.py record \
  --binary target/graphics/release/examples/pty_scale \
  --output target/pty-retention-normal.jsonl \
  --sessions 16 64 --runs 1 --warmups 0 --cycles 24

GLIBC_TUNABLES=glibc.malloc.tcache_count=0 \
python3 scripts/pty-perf.py record \
  --binary target/graphics/release/examples/pty_scale \
  --output target/pty-retention-trim.jsonl \
  --sessions 16 64 --runs 1 --warmups 0 --cycles 24 --malloc-trim

target/graphics/release/examples/session_perf 64 2048 64 --per-cycle \
  > target/session-retention-normal.jsonl
GLIBC_TUNABLES=glibc.malloc.tcache_count=0 PERF_MALLOC_TRIM=1 \
  target/graphics/release/examples/session_perf 64 2048 64 --per-cycle \
  > target/session-retention-trim.jsonl

python3 scripts/pty-perf.py retention target/pty-retention-normal.jsonl
python3 scripts/pty-perf.py retention target/pty-retention-trim.jsonl
python3 scripts/pty-perf.py retention target/session-retention-normal.jsonl
python3 scripts/pty-perf.py retention target/session-retention-trim.jsonl
```

`retention` requires one ordered same-process series per case. It reports first and last four-cycle medians and the last window's range.

The capture context records allocator environment settings. The comparator separates trimmed and untrimmed cases.

Trimming changes subsequent cycles. These captures diagnose memory ownership; they are not timing comparisons or production allocator recommendations.

## Measurement boundaries

`pty_scale` uses child copies of its own executable. Each child switches its PTY to raw mode and answers fixed requests.

Startup ends after every ready byte reaches the terminal parser. Probe latency starts before queuing input and ends after its output reaches the parser.

Single-user probes keep other PTYs idle. Parallel probes address every PTY. Mixed probes compete with one 64 KiB NUL producer.

Half-busy rounds assign NUL bursts to half the PTYs. Work rotates between rounds to avoid a fixed preferred peer.

Throughput measures aggregate bytes delivered to terminal parsers, including transport and scheduling. It is not child write throughput or rendered frame rate.

Each PTY receives four 64 KiB NUL bursts, one printable burst, and one escape-heavy burst. Probe scenarios use twelve rounds; half-busy uses four.

The idle window lasts 100 ms. CPU time, RSS, virtual memory, threads, descriptors, and context switches cover the benchmark process only.

Child memory and CPU are excluded. RSS samples are checkpoints, not peak allocation measurements. Virtual memory includes reserved mappings and thread stacks.

Exit latency includes successful child termination observation. Final resources follow scheduler destruction, while benchmark result storage remains alive.

Repeated cycles recreate and release the scheduler in one process. This exposes retained process resources that independent benchmark invocations would hide.

`session_perf [cycles] [lines] [views]` creates independent views over one replay session. It disables retained session events and bounds scrollback.

Each cycle records repeated output to a durable journal, captures every view, and searches the complete scrollback for a known literal.

Recorded feed time excludes recording startup and final durable synchronization. View capture includes a screen-text equality check and frame capture for each view.

Recovery removes one byte from the final stop frame. It decodes the usable prefix, restores playback, and seeks through every retained output event.

The example checks the recovery status, expected search match count, and restored screen. Recovery time excludes file reading and screen comparison.

Every cycle releases views, playback, recording data, session, and journal file before collecting released resources. The temporary directory remains until process exit.

On Linux glibc, resource checkpoints include anonymous RSS and `mallinfo2` allocated and free space.

Allocated space is `uordblks + hblkhd`; it includes allocator metadata and thread caches. It is not an exact live-object count.

Free space is allocator-owned, not necessarily resident. Ghostty can also allocate terminal pages directly, outside these malloc counters.

`PERF_MALLOC_TRIM=1` records a second checkpoint after `malloc_trim(0)`. The first checkpoint remains untrimmed.

The `--malloc-trim` runner option sets this variable. Disabling glibc thread caches makes allocated-space trends easier to interpret.

`session_perf --per-cycle` emits one JSON object per cycle and releases its result map before the next cycle.

This mode avoids growing measurement storage during retention checks. The default aggregate output remains available.

PTY released checkpoints also discard startup and exit sample buffers. Remaining benchmark result storage has fixed size per cycle.

## Recorded baseline: 2026-12-17

Host: Linux `7.3.9-2-cachyos`, x86-64, AMD Ryzen 9 9950X3D, 32 available logical CPUs.

Compiler: `rustc 1.100.1 (20ddd0171 2026-11-25)`. Build: release, default features plus `recording`, no CPU pinning.

Binary SHA-256:

```text
pty_scale    9f155d1d944ec3a56f7ec63b2f3c16fe398097c17fe64e5c61fb7fb94569ea87
session_perf 0e34439648a13e87ecc67dcb2778234646e680310b8e6b8be4fb0bdcc73f08e1
```

Raw local captures: `target/pty-baseline-20261217.jsonl`, `target/pty-endurance-20261217.jsonl`, and `target/session-*-20261217.json`.

The PTY table reports medians of three fresh-process runs, without discarded warmups. Latency columns are medians of each run's p95.

| Backend | PTYs | Idle RSS KiB | Threads | Idle CPU µs/100 ms | Single p95 µs | Mixed p95 µs | NUL MiB/s | Printable MiB/s | Escape MiB/s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Dedicated | 1 | 5448 | 3 | 6.82 | 97.07 | 27.49 | 342.85 | 265.52 | 115.09 |
| Dedicated | 4 | 6568 | 9 | 7.79 | 100.38 | 152.85 | 848.03 | 377.89 | 147.84 |
| Dedicated | 16 | 9592 | 33 | 13.43 | 100.57 | 258.81 | 886.92 | 353.09 | 143.08 |
| Dedicated | 64 | 20428 | 129 | 25.48 | 110.73 | 599.55 | 1195.97 | 452.62 | 180.50 |
| Dedicated | 256 | 58340 | 513 | 60.16 | 103.45 | 1254.91 | 1231.59 | 439.63 | 180.21 |
| Sharded | 1 | 5452 | 2 | 9.01 | 89.23 | 23.25 | 426.99 | 267.94 | 162.91 |
| Sharded | 4 | 6276 | 2 | 13.41 | 95.62 | 158.65 | 666.16 | 416.53 | 161.34 |
| Sharded | 16 | 8152 | 2 | 13.27 | 107.62 | 200.89 | 782.89 | 438.31 | 170.84 |
| Sharded | 64 | 17088 | 5 | 18.52 | 138.08 | 520.61 | 1139.89 | 443.01 | 156.83 |
| Sharded | 256 | 50380 | 5 | 19.26 | 112.19 | 1228.34 | 1154.21 | 443.68 | 178.76 |

At one PTY, mixed has no busy peer. These values cannot establish a mixed-load latency penalty.

The following table records released resources after three cycles in one process. RSS includes allocator and process-global retention.

| Backend | PTYs | Released RSS KiB, cycles 1 / 2 / 3 | Final threads | Final descriptors |
| --- | ---: | --- | ---: | ---: |
| Dedicated | 16 | 10544 / 11892 / 12480 | 1 | 3 |
| Dedicated | 64 | 21864 / 24584 / 25604 | 1 | 3 |
| Sharded | 16 | 10012 / 10416 / 10476 | 2 | 5 |
| Sharded | 64 | 24536 / 25832 / 25836 | 5 | 11 |

Dedicated workers and PTY descriptors returned to baseline. Sharded resources remained at fixed counts across the three cycles.

RSS did not return to initial process values. These short runs do not establish a leak, a retention cause, or a long-run memory bound.

The session table reports medians across three same-process cycles, with 512 output lines and 512 expected search matches.

| Shared views | Recorded feed µs/512 lines | All-view capture µs | Search µs | Torn journal recovery µs | First loaded RSS KiB | Released RSS KiB, cycles 1 / 2 / 3 |
| ---: | ---: | ---: | ---: | ---: | ---: | --- |
| 1 | 1840.19 | 110.27 | 969.22 | 1056.94 | 8172 | 7700 / 7980 / 8068 |
| 4 | 2053.99 | 153.47 | 1395.73 | 1489.06 | 8444 | 7668 / 8004 / 8036 |
| 64 | 1909.48 | 295.50 | 1101.14 | 1069.30 | 8448 | 7668 / 8000 / 8028 |
| 256 | 1862.63 | 865.57 | 1123.14 | 1071.03 | 8624 | 7660 / 8108 / 8140 |

Each session run ended with one thread and three descriptors. All search and recovery assertions passed.

The 4-view run briefly overlapped the first PTY capture. Treat differences between view counts as descriptive, not controlled comparisons.

The PTY capture took 8.32 seconds. Same-process PTY capture and comparator self-check took 3.26 seconds together.

The comparator matched ten cases against the same capture and reported zero regressions. This checks comparison operation, not a product improvement.

## Released-memory investigation: 2026-12-17

The host, compiler, features, and release profile match the recorded baseline. Other workers used the host, so timings are not comparison results.

Binary SHA-256:

```text
pty_scale    c195b98cadd377f8b29a002086ebd53dc3605e34a02ca074a5384ba36082cdeb
session_perf 6835a2bf53a683fb0525b085c3638196ec064e2d87a17acb3c38c976034c2753
```

Each PTY case ran 24 complete ownership cycles in one process. The session case ran 64 cycles, with 2048 lines and 64 views.

Both normal and diagnostic captures completed. Together, these main captures covered 7680 PTY lifetimes and 128 recording, search, view, and recovery cycles.

The tables show first-four and last-four medians. RSS and malloc space use KiB.

| Normal allocator | Released RSS, first / last | Allocated malloc space, first / last | Last-four RSS range |
| --- | ---: | ---: | ---: |
| Dedicated, 16 PTYs | 12318 / 14184 | 219.85 / 246.54 | 120 |
| Dedicated, 64 PTYs | 24790 / 30316 | 250.19 / 299.02 | 652 |
| Sharded, 16 PTYs | 10520 / 10632 | 170.55 / 201.92 | 0 |
| Sharded, 64 PTYs | 24906 / 25200 | 271.55 / 326.73 | 192 |
| Session, 64 views | 9010 / 9068 | 61.85 / 92.24 | 200 |

Normal RSS and allocated-space growth alone cannot separate live allocations from caches.

The next capture disabled glibc thread caches and trimmed after each released checkpoint.

| Diagnostic | Released RSS | RSS after trim | Allocated malloc space, first / last | Free malloc space, last |
| --- | ---: | ---: | ---: | ---: |
| Dedicated, 16 PTYs | 12588 | 10068 | 84.73 / 84.70 | 6723.30 |
| Dedicated, 64 PTYs | 20726 | 10492 | 84.70 / 84.73 | 15069.26 |
| Sharded, 16 PTYs | 9328 | 5876 | 37.07 / 37.06 | 3762.92 |
| Sharded, 64 PTYs | 20102 | 6504 | 107.99 / 107.97 | 14540.04 |
| Session, 64 views | 6352 | 5656 | 8.67 / 8.69 | 855.31 |

Trimming reclaimed median amounts of 2520, 10190, 3452, 13598, and 696 KiB respectively in the last four cycles.

These are directly observed unused resident pages. They are not live session memory.

With thread caches disabled, allocated malloc space stayed within 48 bytes across the final four PTY cycles. The session value did not change.

First-to-last window changes stayed within 32 bytes for every diagnostic case. No increasing live malloc retention appeared in these scaled runs.

An additional 16-cycle dedicated, 64-PTY control used `MALLOC_ARENA_MAX=1`, disabled thread caches, and trimming.

Its final-window median allocated space was 19.47 KiB. Median RSS after trim was 6082 KiB; the 24-cycle adaptive-arena capture measured 10492 KiB.

This supports allocator arena retention as a substantial part of the dedicated backend's residual RSS.

A separate 16-cycle control disabled the pthread stack cache instead. RSS after trim remained 11906 KiB; this did not support a stack-cache fix.

Dedicated cases released all workers and returned to one thread and three descriptors. Sharded counts stayed at two/five and five/eleven for threads/descriptors.

The sharded pool intentionally retains process-global reactors. All session cycles ended with one thread and three descriptors.

No engine ownership defect was established. The measurement fixes remove retained PTY sample buffers and provide bounded session result storage.

No production trim, arena limit, or cache policy changed. RSS after trim still includes executable mappings, process globals, allocator pages, and benchmark storage.

Raw captures:

```text
target/pty-retention-normal-20261217.jsonl
target/pty-retention-trim-20261217.jsonl
target/pty-retention-one-arena-20261217.jsonl
target/pty-retention-no-stack-cache-20261217.jsonl
target/session-retention-normal-20261217.jsonl
target/session-retention-trim-20261217.jsonl
```

The two main PTY captures and two session captures took 35.86 seconds together. Each auxiliary 16-cycle control took less than five seconds.

Search, restored-screen, torn-tail recovery, and successful child-exit assertions passed throughout.

The comparator matched all 96 normal capture cases against themselves with zero regressions. This checks the comparator, not product improvement.

Fourteen focused checks passed for capture summaries, invalid input, allocator case identity, legacy records, and the default aggregate session output.

These measurements distinguish allocator retention from an increasing live malloc footprint at this scale. They do not prove an hours-long memory bound.

## Limits

These scaled runs cover short workload and ownership cycles, not hours of endurance or all intermediate PTY counts.

The session fixture uses literal ASCII search and small scrollback. It does not establish Unicode-search performance or large-history memory bounds.

Torn journal recovery covers an incomplete final frame, not malformed complete frames, disk failure, or host restart.

No GPU, remote host, external connection, network latency, or physical-device endurance check ran for this baseline.

Use the same commands with larger explicit work counts when a separate measurement requires them. Keep routine checks scaled and scoped.
