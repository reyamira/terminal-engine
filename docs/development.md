# Build and focused development checks

Use a source checkout for commands that use `scripts/` or `crates/`.
Run only checks for the changed behavior and its callers during development.
Keep hardware and network checks separate from compilation proof.

## Local checks

The pull request job runs these two commands. Run them from the repository root:

```sh
cargo fmt --all --check
cargo test --locked --workspace
```

For releases, see [releasing](releasing.md).

## Build and examples

Use Rust 1.96 or newer. Native session source builds need Zig 0.17.1 and `tar`.
The default download path also needs `curl`. Release checks cover Linux x86_64 GNU only.
The source includes macOS support, but releases do not test or package it.
Install ncurses `tic` for embedded Ghostty terminfo with `pty`. Without it the engine uses `xterm-256color`.
Cold builds fetch pinned Ghostty sources and Zig dependencies.
Use `GHOSTTY_SOURCE_ARCHIVE` for the pinned archive and `GHOSTTY_ZIG_SYSTEM_DIR` for a prepared Zig package directory.
See the [native build guide](https://github.com/reyamira/terminal-engine/blob/main/crates/native/libghostty-vt-sys/README.md#reuse-native-build-inputs) for details.
Cargo uses the baseline CPU and shares `target/zig-global-cache` across local builds.
The first build after changing these defaults can rebuild Ghostty. Explicit environment
variables override the defaults. Set experimental options on one command, not in the shell profile.

From the repository root, use `cargo perf-run` for benchmarks in `target/bench`.
Run `bash scripts/verify-release.sh` for a crates.io dry run. It removes its
temporary Cargo builds when the check finishes. Both commands share the Zig cache.

### Limit local build storage

From the checkout root, run `python3 scripts/prune-build-cache.py` to preview cleanup.
Add `--apply` to remove old Cargo build artifacts. The default budget is 48 GiB
with a minimum age of seven days. Set `--budget-gib` and `--min-age-days` to
change these limits. The budget is a target, not a hard quota. Recent or busy
builds can keep usage above it. Cargo rebuilds missing artifacts on demand.
Cleanup leaves benchmark results, release archives and the shared Zig cache alone.

For daily cleanup on Linux, install a trusted copy outside the checkout:

```sh
install -Dm644 scripts/prune-build-cache.py "$HOME/.local/share/terminal-engine/prune-build-cache.py"
install -Dm644 -t "$HOME/.config/systemd/user" scripts/terminal-engine-cache@.{service,timer}
systemctl --user daemon-reload
timer=$(systemd-escape --path --template=terminal-engine-cache@.timer "$PWD")
systemctl --user enable --now "$timer"
```

Repeat the installation after updating the cleanup policy. To stop automatic
cleanup, run `systemctl --user disable --now "$timer"` with the same timer name.

### Why did Cargo rebuild?

Add `-v` to the focused command before running it. Cargo prints `Dirty` and the
reason before compilation starts. For more detail, enable fingerprint logging:

```sh
CARGO_LOG=cargo::core::compiler::fingerprint=info,cargo::compiler::fingerprint=info cargo test --locked -p terminal-engine-operations --test persistent
```

This runs the test, not a simulation. Check the first changed dependency before
clearing any cache. A missing artifact is different from a changed build input.

### Examples

```sh
cargo run -p terminal-engine --example replay
cargo run -p terminal-engine --example live
cargo run -p terminal-engine --no-default-features --features render-cpu --example headless
cargo perf-run -p terminal-engine --features recording,recognition,persistence,automation --example ingest
cargo perf-run -p terminal-engine --features shared-io --example pty_scale -- dedicated 32
cargo perf-run -p terminal-engine --features shared-io --example pty_scale -- sharded 32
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

## Rust API review

Releases do not compare APIs. Review public API changes yourself.
For `1.x` and later minor releases, preserve existing constructors, struct literals,
exhaustive matches, trait implementations, auto traits, feature availability and public dependency types.
Closed enums and public fields constrain future additions.
An optional feature does not make its published Rust API experimental.
Review behavior as well as signatures. Keep session and view mutation on their owner thread.
Wake callbacks must return promptly. Retain leases, guards and backing buffers for their documented lifetime.
Use typed error categories, not display text, for decisions.
Cancellation stops future work; it cannot retract submitted input.
A timeout does not prove cancellation, delivery or process completion.
Dependency type changes can break callers even when local function names stay unchanged.
When reviewing public dependencies, inspect explicit impl headers and generic bounds. Macro expansion can hide additional uses.

## Related guidance

See [diagnostics and errors](diagnostics.md), [compatibility and stability](compatibility.md), and the [capability index](../README.md).
