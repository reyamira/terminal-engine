# Build and focused development checks

Use a source checkout or extracted source bundle for commands that use `scripts/` or `crates/`.
Start with [distribution](distribution.md) for offline inputs, registry archives, and release preparation.
Run only checks for the changed behavior and its callers during development.
Keep hardware and network checks separate from compilation proof.

## Check CI changes locally

Install Python 3.11 or newer.
If changes select validation products, prepare Gihon and install their tools:

```sh
python3 -B scripts/gihon.py --prepare-crate
python3 -B scripts/ci-local.py
```

The command previews the tracked worktree diff with the shared CI planner.
It includes staged edits, unstaged edits, deletions, and both sides of renames.
It excludes untracked files.
The default base is the merge base with local `main`, or `HEAD` when local `main` is unavailable.
It does not fetch branches.

Documentation-only changes return without preparing tools or writing graph state.
Selected changes use the same preflight declarations as hosted CI.
Planning runs when selected products lack a matching receipt.
Only workflow or policy changes require `actionlint` and `PyYAML==6.0.3`.
Changed paths select release tooling, artifact privacy, C ABI declarations, browser metadata and source inventory checks.
The command prints the resulting manifest pin.
The shared store reuses matching receipts and completed work after a failed run.
Preflight producers do not prepare Gihon or start another graph.

Release checks run the `npm` command on `PATH` against a temporary registry on the loopback interface.
The test simulates GitHub’s OIDC service and checks that npm authenticates package uploads and `dist-tag` updates.
It does not publish to npmjs.org or verify the live trusted-publisher configuration.
Hosted preflight matches publication: official Node 26.15.1 with npm 11.21.3.
The workflow checks this npm version before it pins the graph.
Local checks can use newer npm versions when the same behavior test passes.
The release receipt includes the selected Node, npm, and packaging versions.
Release checks also require `packaging==25.0` for Python wheel validation.

Install the Python dependencies in the environment that runs the selected checks:

```sh
python3 -m venv target/ci-tools/python
. target/ci-tools/python/bin/activate
python3 -m pip install --disable-pip-version-check PyYAML==6.0.3 packaging==25.0
```

Install actionlint 1.7.11 on `PATH` to match hosted workflow validation.

To use another local base or preview explicit repository-relative paths:

```sh
python3 -B scripts/ci-local.py --base origin/main
python3 -B scripts/ci-local.py src/graphics/mod.rs
```

For an explicit rename preview, pass both paths.
Explicit paths select a preview only; they cannot be combined with `--act-plan` or `--browser`.
Explicit-path previews do not prepare tools, write graph state or run checks.

To run a known local product through the shared graph, use:

```sh
python3 -B scripts/ci.py local core,remote
```

This executes the named products. An explicit-path `ci-local.py` command only previews routing.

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

### Inspect SDK build costs

Use existing Gihon diagnostics before starting another build.
`result.json` records each product's decision, reuse reason and producer time.
`producer_ns` is `null` for a reused product.
Concurrent producer times overlap. Do not add them to estimate wall time.

Keep build, setup, cache restore, test execution and upload costs separate.
Compare only the changed products with matching inputs, tools, runner images and cache conditions.
Shared hosted runners can differ in load and CPU frequency.
Unmatched runs cannot establish that a change caused a slowdown.

The `native-sdk-seven-language-log` artifact retains `gate.log` and `runner.jsonl`.
When profiling is enabled, `PROFILE` records identify package, preparation, client and replay phases.
Each record includes `phase`, `started_s`, `wall_s`, `user_s`, `sys_s`, `max_rss_kb` and `exit`.
Client checks include packaging, compilation and replacement checks; they are not compiler-only measurements.
Maximum RSS describes the largest measured process, not total concurrent memory.
Use phase intervals to inspect overlap. Buffered log order does not establish execution order.

Runner records bracket cache restore and SDK execution.
They include CPU capacity, pressure, throttling, memory and I/O counters where available.
Unavailable or reset counters remain unknown, not zero.
These records can explain conditions; they do not make hosted runners controlled hardware.

Use a seconds-long local check for the changed product when possible.
Do not schedule a fixed hosted timing campaign or delete shared caches for a cold sample.
Timing evidence never replaces correctness, compatibility, lifecycle, decoder or unchanged-client replay checks.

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
The core group includes the real external-host integration target, CPU raster behavior and the safe VT wrapper.
Library filters never apply to the complete host integration target.
Remote and binding groups keep separate Cargo feature sets, so feature unification cannot hide dedicated-transport coverage.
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
