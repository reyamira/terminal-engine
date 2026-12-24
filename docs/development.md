# Build and focused development checks

Use a source checkout or extracted source bundle for commands that use `scripts/` or `crates/`.
Start with [distribution](distribution.md) for offline inputs, registry archives, and release preparation.
Run only checks for the changed behavior and its callers during development.
Keep hardware and network checks separate from compilation proof.

## Check CI changes locally

Install `actionlint`, Python 3.11 or newer, and the tools for the selected checks.
Prepare the pinned public Gihon CLI, then run the local command:

```sh
python3 -B scripts/gihon.py --prepare-crate
python3 -B scripts/ci-local.py
```

The command previews the tracked worktree diff with the shared CI planner.
It includes staged edits, unstaged edits, deletions, and both sides of renames.
It excludes untracked files.
The default base is the merge base with local `main`, or `HEAD` when local `main` is unavailable.
It does not fetch branches.

Gihon runs the same preflight declarations as hosted CI, plus local workflow lint.
Planning always runs when its inputs lack a matching receipt.
Changed paths select release tooling, artifact privacy, C ABI declarations, browser metadata and source inventory checks.
The command prints the resulting manifest pin.
The shared store reuses matching receipts and completed work after a failed run.
Preflight producers do not prepare Gihon or start another graph.

To use another local base or preview explicit repository-relative paths:

```sh
python3 -B scripts/ci-local.py --base origin/main
python3 -B scripts/ci-local.py src/graphics/mod.rs
```

For an explicit rename preview, pass both paths.
Explicit paths select a preview only; they cannot be combined with `--act-plan` or `--browser`.
Explicit-path previews do not prepare tools, write graph state or run checks.

### Run affected WASM and browser host checks

Use `--browser` to run the browser scopes selected from the tracked worktree diff:

```sh
python3 -B scripts/ci-local.py --browser --base origin/main
```

Gihon runs the same scoped WASM and host products as routine CI.

The WASM scope builds development-profile base and WebGPU modules, then runs the existing Node checks.
The host scope runs the existing Rust library and binary checks, including loopback WebSocket, PTY, and Iroh checks.
The host scope links the shared VT product, which Gihon builds once and reuses. The WASM scope compiles VT for its own target.
These checks create no release archives and do not run the release producer.
They need no browser, Bashkit installation, generated fonts, or GPU.
They do not prove browser rendering or GPU behavior.

Install Rust 1.96.0, Zig 0.17.1, and Node 24 first.
If Zig 0.17.1 is not installed, run `python3 scripts/install_zig.py`. It installs the verified official build below `target/zig` and prints its path.
Set `ZIG` to that path.
For WASM checks, install the `wasm32-unknown-unknown` Rust target and the pinned local binding tool:

```sh
cargo install wasm-bindgen-cli --bin wasm-bindgen --version 0.2.130 --locked \
  --root target/wasm-bindgen-0.2.130
```

Prepare the required tools before running the command.
Cargo and pinned native-source discovery can download missing inputs during browser builds.
The shared graph reuses matching check receipts and compiler caches.
Without `--browser`, the local command does not start these builds.

### Run the Linux plan job with act

Install [nektos/act](https://nektosact.com/installation/index.html) on `PATH` or in `target/ci-tools/bin/`.
Use a local Docker engine.
Prepare Gihon before running this diagnostic.
The command copies the checked program into the temporary snapshot, and the plan job verifies it.
Run only the shared workflow's `plan` job:

```sh
python3 -B scripts/ci-local.py --act-plan --base HEAD
```

The command first runs the shared local preflight checks and routing preview.
It then creates a temporary snapshot of tracked worktree files and a simulated pull request.
Stage new files before this check so the snapshot includes them.
The snapshot has its own Git metadata and commit; the source checkout stays unchanged.
The simulated pull request compares this snapshot with `--base`, including uncommitted tracked edits.
The event marks the repository as a fork and selects only `plan`.
It cannot select publication jobs, dispatch a remote workflow, or run dependent builds.

The command ignores host `.actrc` files, credentials, and default dotenv files.
It copies no other untracked files and no source Git configuration.
It provides an empty GitHub token and does not mount the Docker socket into the job.
Only local Unix Docker sockets are supported.
Trust the checked-out workflow code before running it; a container is not a security sandbox.

Downloaded actions persist under `${XDG_CACHE_HOME:-$HOME/.cache}/terminal-engine/ci-local/`.
Use `--cache-dir` to select another local directory.
The local plan skips GitHub's cache lookups and artifact uploads, and starts no cache server.
The default runner image is `ghcr.io/catthehacker/ubuntu:act-24.04`.
For a fixed runner, use `--image` with a reviewed image digest.
The image must provide Python, Git, Node.js, and the tools used by the selected plan steps.

The command uses act's [`--action-offline-mode`](https://nektosact.com/usage/runners.html#using-local-runner-images) and `--pull=false`.
Cached actions and images stay reusable without forced refreshes.
Missing actions or images can still download, and plan steps can access public services.
This option is not a network sandbox.
Without `--act-plan`, the command runs preflight checks through Gihon without starting act.
See the official [event and job options](https://nektosact.com/usage/index.html) for act's simulation limits.
Local success does not prove hosted permissions, attestations, cache trust, or publication behavior.

### Compare seven-SDK CI timings

Use only `native-sdk.yml` with `scope=clients` on GitHub's `ubuntu-24.04` x86_64 runners.
Do not use a release workflow, `scope=full`, or another runner provider for this comparison.
Timing is diagnostic evidence, not an automatic performance gate.
Keep all existing correctness checks enabled.

Before scheduling runs, define A, B, the intended change, and the expected affected phase.
Pin both revisions and use the same profiling code on each.
Read the measured time of each product from `result.json` in the log artifact.
For an authorized comparison, dispatch each selected ref with:

```sh
gh workflow run native-sdk.yml --ref "$REF" \
  -f scope=clients -f apple_runner=github
```

Run five matched pairs, alternating A/B and B/A order.
Schedule one comparison job at a time, close together, without overlapping repository builds.
Each job must use a fresh hosted runner; do not substitute repeated commands in one warm checkout.
Record every run ID, attempt, source SHA, order, and exclusion reason.
Do not discard slow successful runs after seeing their timings.

Match the runner image version, CPU model, available CPU count, CPU quota, tool versions, features, and stress settings.
Match the restored VT, compiled dependency, and language-tool cache keys, not only the requested cache key.
Separate exact hits, fallback hits, and misses.
Keep cold-cache measurements separate from warm-cache measurements.
Do not delete shared caches to create a cold sample.
If an image or cache changes during collection, start a separate group.
If these conditions cannot be matched, report the comparison as inconclusive.
Hosted runners can still differ in host load and CPU frequency under matched labels.

Collect existing evidence without starting another run:

```sh
run=51181810507
attempt=1
mkdir -p "target/sdk-comparison/$run-$attempt"
gh run view "$run" --attempt "$attempt" \
  --json databaseId,attempt,headSha,event,createdAt,startedAt,conclusion,url,jobs \
  > "target/sdk-comparison/$run-$attempt/run.json"
gh run view "$run" --attempt "$attempt" --log \
  > "target/sdk-comparison/$run-$attempt/run.log"
gh run download "$run" \
  --name native-sdk-seven-language-log \
  --dir "target/sdk-comparison/$run-$attempt/artifact"
```

Artifact selection is run-scoped, not attempt-scoped; match record timestamps to the chosen attempt.
If artifacts have expired, report missing evidence rather than treating it as a zero measurement.

Use the named seven-SDK job, not the entire workflow duration.
Record job wall time, the SDK step interval, and `diagnostics.total_ns` from `result.json` separately.
The gate duration excludes workflow setup, cache restore, and artifact uploads. It includes the decoder checks.
Compare only runs that built the same products. A reused product has no producer time.
The API step interval also includes shell startup and uses second-resolution timestamps.
Record setup and cache durations separately so a faster gate cannot hide slower preparation.
Creation-to-job-start time includes dependencies and scheduling; it is not pure runner queue time.
Compare job time with the sum of non-skipped step intervals to locate unattributed overhead.
Do not use skipped-job timestamps; GitHub can report their completion before their start.

For each matched pair, report `B - A` seconds and `100 * (B / A - 1)` percent.
Report each group's median, minimum, maximum, and median absolute deviation (MAD).
MAD is the median absolute distance from that group's median.
Report the median paired change; do not compare only the fastest runs.
Choose a practical threshold before collecting results: by default, both 5 seconds and 5% of the baseline gate median.
Treat that threshold as a review trigger, not a CI failure condition or a statistical confidence bound.
For a candidate improvement, all five paired gate changes must favor B.
The median saving must exceed both thresholds.
The absolute median paired change must also exceed twice the larger group MAD.
Require the affected phase to support the explanation and job wall time to show no material offsetting regression.
Apply the same rules in reverse for a candidate regression.
Call smaller, stable changes “no material change.”
Call mixed directions, large spread, missing samples, or unmatched conditions “inconclusive.”
Add matched pairs only under a stated collection limit; do not rerun until a preferred result appears.
Keep correctness failures separate and investigate them before drawing performance conclusions.

#### Read the profile and runner evidence

The `native-sdk-seven-language-log` artifact contains `gate.log` and `runner.jsonl`.
Profiling adds `PROFILE` records to `gate.log`; normal validation does not require profiling.
Records identify package, compatibility-library, preparation, client-check, and replay phases.
Each record includes `phase`, `started_s`, `wall_s`, `user_s`, `sys_s`, `max_rss_kb`, and `exit`.
Client checks include packaging, compilation, and candidate/replacement checks; they are not pure compiler measurements.
User and system CPU include waited-for descendants.
Maximum RSS describes the largest process measurement, not total concurrent memory.
Compare `[started_s, started_s + wall_s]` intervals to see overlap.
Do not add overlapping wall times or infer completion order from log order.
Buffered task output appears in task order.
The existing `PASS` and `DURATION` values have integer-second resolution.

Runner records bracket `before-cache-restore`, `after-cache-restore`, `before-sdk-gate`, and `after-sdk-gate`.
Use each after-record's `interval` with its matching before-record.
Compare CPU identity and capacity before comparing elapsed time.
Inspect CPU busy, I/O wait, steal, pressure stalls, cgroup throttling, memory, and I/O deltas where available.
High CPU time with high wall time can indicate more work or less parallel progress.
Similar task CPU time with higher wall time can indicate waiting or contention.
Neither pattern proves a cause without matching phase and runner evidence.
Host counters cover all VM work; cgroup counters cover all work in their scope.
Snapshots can miss bursts and CPU-frequency effects.
Virtual machines can hide steal and pressure information.
Treat unavailable or reset counters as unknown, not zero.
Do not sum I/O counters across stacked disk devices.
These records explain conditions; they do not turn shared runners into controlled hardware.

#### Historical evidence and limits

The following successful PR runs used image `ubuntu-24.04` version `20261129.29.1`:
[51181810507](https://github.com/reyamira/terminal-engine/actions/runs/51181810507) and
[51183159887](https://github.com/reyamira/terminal-engine/actions/runs/51183159887).
Both restored the same VT key, compiled-cache fallback key, and language-tool key.

| Measurement | 51181810507 | 51183159887 |
| --- | ---: | ---: |
| Seven-SDK job wall | 186 s | 229 s |
| Creation to job start, including dependencies | 13 s | 18 s |
| Job start after planner completion | 3 s | 2 s |
| Rust/Python setup step | 18 s | 10 s |
| Compiled-cache restore step | 16 s | 19 s |
| SDK step interval | 121 s | 170 s |
| `DURATION SDK gate` | 121 s | 169 s |
| Initial Cargo compilation, Cargo's timer | 17.73 s | 25.22 s |
| Fixture Cargo compilation, Cargo's timer | 20.44 s | 29.91 s |
| Swift client check | 64 s | 91 s |
| Kotlin client check | 63 s | 90 s |
| Unattributed job time beyond step intervals | 5 s | 5 s |

The gate increased by 48 seconds, or 39.7%; total job time increased by 43 seconds.
The six non-C client checks increased by approximately 42–51%.
This broad slowdown is consistent with a runner-wide effect, but does not establish its cause.
The API intervals show no inter-step scheduling gap that explains the increase.
Unattributed job overhead remained 5 seconds in both runs.
Buffered parallel-task logs cannot establish internal idle gaps; use profile intervals for that question.
The setup change and different revisions prevent a controlled A/B conclusion.
Two unmatched samples show spread, not a reliable variance estimate or evidence that the change caused a regression.
Neither run contains the new CPU-time and runner snapshots needed to distinguish extra work from slower execution.

## Run the behavior contracts locally

Prepare the pinned Gihon CLI before running the public behavior command:

```sh
python3 -B scripts/gihon.py --prepare-crate
bash scripts/check-behavior.sh all
```

The command uses the shared Gihon graph, including its verified VT dependency and completion receipts.
It runs the same Linux contract groups, filters, features and Rust 1.96.0 compiler as hosted CI.
For a focused change, name the groups, for example `bash scripts/check-behavior.sh remote,bindings`.
The groups are `core`, `remote`, `bindings` and `operations`. Each group keeps its own feature set.
Gihon reuses matching check receipts and completed work after a failed run.
Compiled files stay in `target/behavior/cargo`.
Executed checks print build and test durations; the command prints each product's decision.
The graph calls `scripts/behavior-producer.sh` internally. That producer does not start another graph.

## Build and examples

Use Rust 1.96 or newer. Native sessions target Linux and macOS and require Zig 0.17.1, `curl` and `tar`. Install ncurses `tic` for embedded Ghostty terminfo with `pty`. Without it the engine uses `xterm-256color`. Cold builds fetch pinned Ghostty sources and Zig dependencies. `GHOSTTY_SOURCE_ARCHIVE` can point to the pinned archive and `GHOSTTY_ZIG_SYSTEM_DIR` to a prepared Zig package directory.
Set `ZIG_GLOBAL_CACHE_DIR` to an absolute path to reuse Zig's cache across
workspaces. Keep this cache separate from the pinned release inputs.

```sh
cargo run -p terminal-engine --example replay
cargo run -p terminal-engine --example live
cargo run -p terminal-engine --no-default-features --features render-cpu --example headless
cargo run --release --locked -p terminal-engine --features recording,recognition,persistence,automation --example ingest
cargo run --release --locked -p terminal-engine --features shared-io --example pty_scale -- dedicated 32
cargo run --release --locked -p terminal-engine --features shared-io --example pty_scale -- sharded 32
EGL_PLATFORM=surfaceless cargo run -p terminal-engine --features native-offscreen --example gpu
```

The `ingest` example measures parsing, views, frame updates, recognition and snapshots. Add `-- --timing` or `-- --memory` to run one group. Compare the same release profile, hardware and workloads. This does not measure PTY or presentation latency.

With `native-offscreen`, keep one `NativeGpuRenderer` per view. Call `View::render_gpu`
for a frame lease or `capture_gpu` for readback. Continue servicing the owner
and honor each `gpu_deadline`, even while hidden. `View::set_gpu_font` and
`set_gpu_appearance` affect presentation only. The session owns the terminal
grid and PTY size. Scrolling, selection and search stay local to each view.

The default `shared-io` transport uses adaptive Mio shards. Each shard handles
both I/O and process supervision. Wake callbacks must not block: one blocked
callback stalls the whole shard.

For a dedicated I/O worker and supervisor per PTY, set `default-features = false`
and `features = ["pty", "png", "schema"]`. Cargo unifies features across
dependencies. If another dependency enables `shared-io`, use
`transport::with_backend(Backend::Dedicated, || ...)` around
the spawn to select dedicated workers for that session.

Selection is thread-local and does not move existing sessions. The sharded
backend grows the shard limit by one per 16 active PTYs, capped at available
parallelism or four, whichever is smaller. Workers start on demand.
Use `transport::with_shard_limit` to override placement for new sessions (1–64).

For example, run `pty_scale sharded 128 4` with four shards or omit the last
argument for adaptive placement. A limit of one runs a unified reactor.
The benchmark records zero for an unspecified limit.

`pty_scale` reports one JSON line per Linux run. It measures batched startup,
idle CPU over 100 ms, one interactive peer, concurrent probes, one busy peer,
half busy peers and all-peer bursts (NUL, printable and escape-heavy output).
Each burst is 64 KiB. Exit latency starts at the individual quit request
and ends at the scheduler's exit notification. Shutdown includes the whole
exit batch and owner teardown. CPU and memory exclude child processes.

Memory cases use fresh processes with 16 sessions each. Linux RSS includes allocator and shared-page effects. `accounted_bytes()` counts selected native allocations, view replicas, frame buffers and active recording storage. It is not an RSS estimate. A stopped recording belongs to the caller.

The `native-offscreen` feature requires native Linux x86_64 GNU, EGL, desktop OpenGL 4.3+, GBM, Fontconfig, FreeType and HarfBuzz. See the [native build guide](https://github.com/reyamira/terminal-engine/blob/main/crates/native/libghostty-vt-sys/README.md) for build and redistribution requirements.

The external consumer gate checks a separate Cargo graph without workspace patches.
For a focused interchange check, run:

```sh
scripts/check-external-consumer.sh --features interchange
```

This feature requires cached native inputs: `GHOSTTY_SOURCE_ARCHIVE` or
`GHOSTTY_SOURCE_DIR`, plus `GHOSTTY_ZIG_SYSTEM_DIR`.
The fixture checks portable playback, binary output, dimensions, disclosure,
byte limits and integrity failures through the public API.
It needs no PTY, display server or network connection.

The engine adapts Gizmo's terminal core and native bindings. Keep the original `UPSTREAM`, `LICENSE`, native notices, and `resources/ghostty/NOTICE.txt` with their sources. Bundled components retain their own licenses.

## Performance measurements

See the [performance guide](performance.md) for PTY recording, comparison, and measurement limits.

## Remote reliability checks

For isolated Linux outage and NAT migration checks, run
`cargo run --release --manifest-path scripts/patchbay/Cargo.toml -- --require`.
For a direct → relay → direct check, append `relay` to that command.
The lab runs its own relay and drops UDP in a private network namespace.
It checks input during the outage with and without a network-change notification.
These checks need unprivileged user namespaces, `ip`, `nft`, `tc`, netem and devpts.
Exit 77 means the platform cannot run the lab.
Append `shaped` to test migration with delay, loss and a rate cap. Use
`multi-relay` to exercise the loss of successive self-hosted relays. Neither
test crosses a real WAN. For two authorized machines, follow the [wan_pair
example](../crates/remote/examples/wan_pair.rs). Use separate test identities.
For an operator-controlled migration check, set `"roam":true` on the client only.
Configure an authorized relay on both machines and keep it reachable throughout.
Wait for the first direct sample. At the second prompt, interrupt only the direct path.
Restore it at the fourth prompt. Allow enough time in the host and client `seconds` budgets.
The client requires direct, relay, relay, direct and direct samples on one connection before testing explicit replacement.
These samples record the selected path, not proof of the underlying physical network.
Record the interface changes separately. Never disrupt a production network for this check.

For a live read-only check, run `cargo run -p terminal-engine-remote --features tailnet --example reliability_tailnet -- --help`.
`status` checks one LocalAPI socket without contacting peers. `listen` and
`dial` require two nodes with preconfigured test keys and capability grants.
Neither mode enrolls devices or changes policy.

To exercise writer turnover with two long-lived devices and a live PTY, run
`cargo test -p terminal-engine-remote --features device --test device device_soak -- --ignored`.
Set `TERMINAL_ENGINE_SOAK_ROUNDS` for the desired number of revocation cycles.

## Private Iroh experiments

These standalone experiments use local test identities and loopback sockets.
They do not change the engine's dependencies, enrollment or discovery defaults.

```sh
cargo run --release --locked --manifest-path scripts/iroh-lab/Cargo.toml --features blobs --bin blobs
cargo run --release --locked --manifest-path scripts/iroh-lab/Cargo.toml --features directory --bin directory
```

The benchmark compares one export through the default transfer, a separate
Iroh filesystem store and the integrated `blobs` feature. Loopback timings
do not predict performance over a WAN. The experimental directory uses Docs for
replicated metadata and Gossip for hints. The host remains responsible for
permissions. Revocation cannot erase metadata a peer has already copied.

On Linux, compare larger transfers with network delay and packet loss:

```sh
cargo build --release --locked --manifest-path scripts/iroh-lab/Cargo.toml --features blobs --bin blobs
scripts/iroh-lab/transfer-bench.sh "${CARGO_TARGET_DIR:-scripts/iroh-lab/target}/release/blobs"
```

This requires unprivileged user and network namespaces, `ip`, `tc`, `ethtool`
and `ping`. The experiment changes only the isolated loopback interface.

## Rust API review and release checks

Compare published Rust APIs with a registry release, not a Git revision:

```sh
python3 scripts/check-api.py 0.9.0
```

The gate requires nightly Rust, `cargo-public-api` and `cargo-semver-checks`.
It checks every published workspace library with full API features, default
features, and no default features. Each baseline consumer selects one crate.
This prevents feature unification from hiding a removed default or optional API.
Native linking and binding-generator features do not add Rust APIs and stay excluded.
The full VT surface includes its optional allocator, PNG, logging and tracing APIs.
The allocator feature needs Rust 1.100 or newer, even though other APIs support 1.96.

For a focused change, select one crate and one feature set:

```sh
python3 scripts/check-api.py 0.9.0 --package terminal-engine --feature-set minimal
python3 scripts/check-api-test.py
```

Published release candidates can also be baselines, for example `0.10.0-rc.1`.
Use canonical `X.Y.Z` or `X.Y.Z-rc.N` versions, with a positive RC number.

Do not use a focused result as evidence for the full release gate.
The default report directory is `target/graphics/api-diff/0.9.0/`.
`CARGO_TARGET_DIR` changes its parent. Default and minimal reports have separate subdirectories.
Review `.txt` API diffs, `.surface.json` construction, extensibility and foreign-type
inventories, `.features.json` manifests, and `.status.json` results.
`tools.json` records tool versions. `workspace.json` records published and unpublished package boundaries.
Published baseline JSON stays cached; candidate JSON is always rebuilt.
The isolated release-profile rustdoc build sets `DOCS_RS` only to skip native linking.
It provides no runtime, native ABI, GPU, wire-format or generated-binding proof.

The maintained semver checker applies the candidate's version-aware release policy.
Same-version and patch checks remain strict. A `1.x` minor release cannot remove existing APIs.
A `0.x` minor bump or a major bump permits breaking changes.
These rules compare numeric versions. RC increments and promotion to the same stable version remain strict.
For those releases, a separate compatible-release diagnostic still runs and saves `.compatible.txt`.
Its nonzero status can mean a lint or a tool error; it is not a machine-readable break classification.
The version-aware check remains the authoritative gate and fails on tool errors.
Removed Cargo features and their expanded feature relationships fail unless the version permits breaking changes.
This includes default and optional features, local aliases, and dependency feature edges.
Equivalent direct and transitive edges do not fail.
Review new defaults, dependency requirements and MSRV changes in the manifest reports.
For `1.x`, preserve existing constructors, struct literals, exhaustive matches,
trait implementations, auto traits, feature availability and public dependency types.
Closed enums and public fields constrain future additions.
The surface inventory records public struct shapes, public fields, private-field
restrictions and external construction syntax. Constructor methods remain in the API diff.
It records each variant's extensibility separately from its parent enum.
An open enum can still have closed variants that consumers construct and match.
An optional feature does not make its published Rust API experimental.

The unpublished `terminal-engine-bindings` crate has no registry Rust baseline.
Use the [native SDK checks](client-interfaces.md#build-and-check-an-archive) for C clients and schema upgrades.
Node and browser crates use separate workspaces and remain outside this Rust release gate.
Their generated interfaces need separate consumer checks.
Standalone Iroh labs also remain experimental and outside the published API contract.
Existing optional APIs in published crates remain checked, including directory and native rendering APIs.

Review behavior as well as signatures. Keep session and view mutation on their owner thread.
Wake callbacks must return promptly. Retain leases, guards and backing buffers for their documented lifetime.
Use typed error categories, not display text, for decisions.
Cancellation stops future work; it cannot retract submitted input.
A timeout does not prove cancellation, delivery or process completion.
Dependency type changes can break callers even when local function names stay unchanged.
The foreign-type inventory includes explicit impl headers and generic bounds, but macro expansion can still hide coupling.
Public dependency policy violations fail even when the version permits breaking changes.

## Related guidance

See [diagnostics and errors](diagnostics.md), [compatibility and stability](compatibility.md), and the [capability index](../README.md).
