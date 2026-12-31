# Diagnostics and errors

Use structured state for decisions and display text for human troubleshooting.
Do not parse error messages or treat silence as application readiness.

## Select the diagnostic surface

| Owner or interface | Read | What it establishes |
| --- | --- | --- |
| Rust session | `Session::diagnostics()` | Owner work, exit and drain state, transport pressure, byte counts, and protocol evidence |
| Scheduler | `service_statistics()` and `diagnostics()` | Service work and reported resource use, not total process memory |
| Privacy-safe observability | `Session::metrics()`, `Scheduler::metrics()`, and `observability` | Typed resource aggregates, latency histograms, and bounded content-free traces |
| Owned PTY | `transport_diagnostics()` and `input_delivery(receipt)` | Queue pressure and admitted byte delivery, not child consumption |
| Operations CLI, JSON lines, or MCP | `diagnostics` and `delivery` | The same host contracts, subject to operation grants |
| Native remote connection | `Client::diagnostics().await` | Connection lifecycle, generation, negotiated support, routes, and command evidence |
| Typed remote telemetry | `Client::telemetry()` and `telemetry::RemoteTelemetry` | Identifier-free local command evidence, connection transitions, and path health |
| Fixed remote target | `TargetClient::diagnostics()` | Local lease evidence, synchronization, exit, drain, and the last uncertain input ID |
| Python or Node.js session | `Session.diagnostics_json()` | Content-free session state |
| Rust renderer | `fallback_diagnostic()` and `fallback_reason()` | Backend selection and fallback cause |
| Browser WebGPU | `WebGpuUnavailableError.code`, `FontLoadError`, and `onDeviceLost` | Initial availability, font loading, and device loss |
| Durable capture | Journal handle or `archive.status()` | Capture failure or queue exhaustion, not terminal failure |
| Device owner panel | `diagnostics` | Local service counters |

`awaiting_activity` means that the engine sees no pending work. It does not mean that the shell is ready for input.
A remote diagnostic can set `transport_snapshot_available` to false while another call owns the connection state.
Missing transport fields then mean unavailable evidence, not a disconnected peer.
Cached lease state never overrides host authority.

## Handle core errors

`terminal_engine::Result<T>` carries `terminal_engine::Error`.
Match `error.kind()` and keep a wildcard arm because `ErrorKind` is non-exhaustive.

| `ErrorKind` | Response |
| --- | --- |
| `InvalidInput` | Correct the supplied dimensions, limits, or arguments. |
| `InvalidData` | Reject invalid imported data. Do not restore an untrusted snapshot. |
| `State` | Recheck the operation's required session state. |
| `Unsupported` | Choose a supported owner, platform, feature, or backend. |
| `Rejected` | Inspect the relevant policy and current authority. |
| `LimitExceeded` | Inspect configured limits and pressure before admitting more work. |
| `Io(kind)` | Use the contained I/O category and the operation's side-effect contract. |
| `Native` | Keep the display error for local debugging and record the native build configuration. |

An error does not prove that an earlier step had no effect.
Check admission receipts, operation results, and capture status before deciding what to do next.

## Handle automation outcomes

Automation uses `automation::Error`, not only the core error categories.

| Outcome | Response |
| --- | --- |
| `PendingOutput` | Service received output, then take a fresh observation before submitting input. The rejected operation submitted no input. |
| `StaleRevision` | Refresh the observation and review the action again. Do not remove the guard automatically. |
| `SignalGap` or `EventGap` | Establish a fresh baseline. Missing retained evidence does not prove that an event never occurred. |
| `TimedOut` or `Cancelled` | Stop the wait. Inspect any input receipts before another action. |
| `InputExceedsBudget` | Review the action and sequence budget before another submission. |

A timeout does not stop a process unless the execution API explicitly owns that shutdown.
`Idle` measures output inactivity. It does not prove readiness or completion.
`Exited` requires process exit and final drain.
A capture safety timeout is not an explicit synchronized-output release.
See [automation](automation.md) for waits, execution, and capture evidence.

## Handle remote uncertainty

Remote errors include `Denied`, `Busy`, `Disconnected`, `Uncertain`, `Invalid`, `Io`, and host-reported `Remote` errors.
Keep the UUID of every input until its result is known.
After an uncertain write, query its receipt instead of sending the bytes again.
A missing receipt does not prove non-delivery. Receipt retention is bounded.
Cancellation or connection replacement can leave local writer state uncertain.
Claim again or release explicitly before further input.
Do not replay an interaction after a partial failure.

Protocol capability checks establish implementation support, not permission or writer ownership.
For remote setup and receipt retention, see [remote sessions](remote.md).

## Handle shutdown and storage failures

Inspect shutdown `timed_out`, `termination`, and `output_drained` separately.
A shutdown timeout does not discard queued bytes or cancel shutdown.
Keep servicing the session to finish drainage.
For detached descendants and platform limits, see [embedded shutdown](embedding.md#stop-an-owned-terminal).

A journal or archive failure stops that capture path, not the terminal.
Check the status before assuming that output is durable.
Run blocking flush operations outside the event loop.
Recovery diagnostics distinguish incomplete final data from invalid data.
For checkpoint dependencies and retention, see [recording and recovery](recording-recovery.md).

## Diagnose frame pacing

Use `observability::GraphicsReport::renderer` after backend selection or fallback.
For direct integrations, use `GraphicsReport::cpu` or pass the configured surface to `GraphicsReport::gpu`.
The report includes session image permissions and limits. It does not grant access.
Enable `GpuRenderer::set_performance_tracking(true)` for upload counts and CPU encoding times.
GPU payload estimates exclude driver allocations.

Keep one `observability::FramePacing` per surface. Call `record` with the render outcome, work duration and monotonic timestamp.
`metrics()` counts skipped frames and work time. `intervals()` tracks time between successful frames.
Call `pause()` when the surface becomes hidden. Use compositor feedback to measure display cadence;
submission timestamps measure application throughput instead.

## Diagnose browser WebGPU

`unsupported` means the browser or page has no WebGPU API. Check the browser and use a secure context.
`no-adapter` means the browser found no compatible adapter. `no-device` means it could not supply the requested device.
For `FontLoadError`, check the font URL and file format. Additional font failures reach `onError`.
After device loss, wait for recovery. If recovery fails, use `surface.recover()` or remount with the text surface.
See [Draw with WebGPU](client-interfaces.md#draw-with-webgpu) for the fallback sequence and device ownership.

## Share diagnostics without content

Session diagnostics exclude text, command arguments, paths, and process names.
Remote connection diagnostics exclude identities, addresses, URLs, and raw errors.
Target diagnostics can contain an input UUID, but no input payload.
Renderer diagnostics summarize backend decisions. Full renderer errors remain local debug information.

Do not add raw output, recordings, snapshots, semantic timelines, configuration, keys, or endpoint files to routine diagnostic logs.
Those artifacts can contain secrets or sensitive metadata.
If a report needs such data, obtain consent and use private storage.

For a useful report, include the package version, enabled features, operating system, owner model, structured error category, and relevant counters.
State whether evidence came from compilation, a local process check, a network check, or physical GPU hardware.

For bounded metrics, latency measurements, and lifecycle traces, see [observability](observability.md).

See the [compatibility policy](compatibility.md) and [capability index](../README.md).
