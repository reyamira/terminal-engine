# Embed sessions and views

Use this path when your application owns the event loop, session collection, or presentation.
Enable `session` for attached streams or replay. Enable `pty` to let the engine own local processes.
See the [feature table](../README.md#features) before selecting a smaller build.

## Start with an owner

1. Choose `Session::spawn`, `Session::attach`, or `Session::replay` below.
2. Keep servicing output through final drain, including after process exit.
3. Give each independent observer its own view and update cursor.
4. Connect the event-loop waker before waiting for changes.

Run the local [live example](../examples/live.rs) from a source checkout:

```sh
cargo run --release --locked --example live
```

## Decide what the application trusts

| Input | Engine boundary | Application responsibility |
| --- | --- | --- |
| PTY output, OSC and semantic events | Parse and attribute reports. A process can print its own claims. | Do not authorize a command, payment, path or identity from displayed text or event metadata. |
| Clipboard and hyperlinks | Clipboard access defaults to denied. A link describes a target, not approval to open it. | Require user intent. Check the actual destination and scheme, not only the label. |
| Recorded output | Playback cannot grant new access to host image files or shared memory. | Keep captures private. Use portable imports for untrusted data, not native snapshots. |
| Live native restore | The caller supplies the host policy. Restoring state does not restore access rights. | Authenticate the source and check build compatibility. Do not copy permissive options from another session. |
| Remote operations | Transport identity, capabilities, permissions and writer ownership are separate checks. | Protect enrollment credentials, revoke lost devices and obtain a new writer grant after reconnect. |
| Input delivery | A receipt tracks admission or delivery, not execution. | Retain the request ID. Resolve uncertain outcomes before repeating a side effect. |

Treat a local PTY as code execution under the host account, not a sandbox.
Limit the environment, file descriptors and filesystem access before starting untrusted programs.
See [terminal intelligence](intelligence.md#clipboard-and-hyperlinks), [device authorization](device.md) and [recovery](recording-recovery.md).

## Embedding

For example, a tool that only processes shell events needs no native toolchain:

```toml
[dependencies]
terminal-engine = { path = "../terminal-engine", default-features = false }
```

Cargo combines features requested by dependents. Use one Ghostty source across the workspace. Cargo rejects two `links = "ghostty-vt"` packages, even when the versions match. An existing host can keep its PTY and use `session` without `pty`, but must replace its native emulator. A workspace with several engine clients should use `[workspace.dependencies]` and forward optional features from the clients that need them. For publication to crates.io, the engine and both native dependencies need registry releases first.

Choose the owner of the stream:

- `Session::spawn` starts an interactive shell. `spawn_command` runs a supplied `std::process::Command` with its arguments, without adding shell hooks. Use `Scheduler::wait` and `service` to drive sessions, or integrate `set_waker`, `tick`, and `next_deadline` into the host event loop. For a final screen, wait for both exit and drained output.
- Dropping an owned session sends `SIGHUP` to the shell group and reaps the direct child. On Linux, the engine also tracks a separate foreground job if it can open and verify its leader's pidfd before hangup. The leaders share one 500 ms grace period. Linux 6.9+ supports escalation to the pinned foreground group. Older Linux kernels support only its pinned leader. On macOS, the engine relies on terminal hangup for separate foreground jobs. It does not force-stop them by a possibly reused group ID. Detached jobs and other background groups are outside this policy.
- `Session::attach` leaves the process with the host. Implement `HostTransport` for ordered writes and resize. Call `feed` for output, then `finish_attached` after the last bytes. Writes run synchronously; queue them without blocking the owner thread. See `tests/host.rs`.
- `Session::replay` and `Session::restore` do not start a process or send replies. A snapshot preserves VT state, not intelligence claims, session identity, input authority or a running program. Use trusted snapshots from a compatible native build. A reviewed file-pinned restart through `Session::resume` creates a new Linux process.

Use `Session::termination()` to distinguish normal exit, Unix signal termination
and wait failure. `exit_code` is only a numeric projection. Attached hosts can
provide structured status with `finish_attached_with_termination`.

When the host owns the session registry, use `SessionService::service_while`
with sessions in stable order, a `ServiceBudget` and an interrupt check.
Install a nonblocking waker and honor `next_deadline`. Each turn finishes healthy
sessions even when interrupted between buffers. Resize processes the finite
backlog at the old dimensions first. Attached hosts must feed earlier output
before requesting the resize.

`SessionOptions.identity` controls launch identity, ENQ and XTVERSION. Inspect
active input protocols with `input_modes()` and cursor state with `input_cursor()`.
`ReplyPolicy::Native` lets Ghostty answer queries. With `HostManaged`, the host
supplies replies via `send_reply`; `Disabled` suppresses automatic replies.
Explicit input, including paste, remains separate from query responses.

Views that follow the live screen can share one native replica. Each view keeps independent rendering state. Scrolling, search and selection stay local and can require a separate replica. Views never open new file-backed or shared-memory images. The primary session also disables these accesses and OSC clipboard access by default.

Call `View::review()` for revision-scoped review state. Use that revision for
`review_seek` and `review_set_selection`. Refresh the snapshot after eviction
or a stale revision instead of reusing old coordinates. `review_set_needle`
starts a search; `review_follow_live` returns to the live viewport.

Set explicit scrollback, image and event limits for untrusted streams. By default, scrollback and images have no configured cap and the event journal uses an anonymous file. `event_retention: Some(0)` disables journal retention without disabling intelligence. Event payloads and snapshots can contain sensitive text.

## Stop an owned terminal

For event loops, call `Session::request_shutdown(grace_period)` and keep
servicing the scheduler. For a single owner that can block, use
`session.shutdown_and_drain(ShutdownOptions::default())`. The default allows
250 ms for hangup handlers within a one-second total timeout.

Check `timed_out`, `termination` and `output_drained` separately. A timeout
does not discard queued bytes or cancel shutdown. Continue servicing the
session to finish. The terminal remains available for inspection.

For a whole scheduler, call `request_shutdown_all` once. Inspect `requests()`
for individual failures, then use the normal service loop and `shutdown_status`.
One deadline covers the original set. Missing sessions do not count as drained.

This targets owned process groups, not descendants that detach into other
sessions. Linux needs process-group signaling through pidfds (6.9 or newer).
On older Linux kernels, `ShutdownSignalMode::ProcessGroupWithLeaderFallback`
allows signaling the pinned leader alone. This cannot stop its whole group.
On macOS, group signaling stops when the direct child is reaped.
Attached and replay sessions return `ErrorKind::Unsupported`.

## Resource budgets

Set `SchedulerConfig.resources` to share scrollback and decoded-image budgets across sessions. Image budgets cover both screens. Ghostty prunes whole scrollback pages, so these limits do not cap total process memory.

Use `set_session_active(id, false)` for background sessions. They still receive output. Reduced budgets can permanently discard history and images. `idle_compression_after` controls when native compression starts.

Use `service_statistics()` for counters and `diagnostics()` for detailed memory, throughput and queue information. Memory totals cover the reported allocations, not the entire process. For scheduled sessions, change individual allowances with `set_session_resource_limits`.

## Related guidance

See [diagnostics and errors](diagnostics.md), [compatibility and stability](compatibility.md), and the [capability index](../README.md).
