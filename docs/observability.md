# Observability

Use `terminal_engine::observability` with the `session` feature.
Use `terminal_engine_remote::telemetry` for native remote connections.
These APIs provide structured evidence without terminal content or arbitrary labels.
They add no exporter, background task, polling interval, or network request.

## Existing infrastructure

The engine already measures session throughput, native memory, transport pressure, and scheduler service.
It also exposes independent output observers, input receipts, remote lifecycle notifications, and native route-health events.
Observability reuses those boundaries instead of installing another capture sink or transport.
The existing `diagnostics()` methods remain available for owner troubleshooting.

| API | Evidence |
| --- | --- |
| `Session::metrics()` | Content-free state, measured resource components, ingest work, and owned-PTY input byte counts |
| `Scheduler::metrics()` | Current-session resource and IO sums, readiness, pressure, resource failures, and lifetime service fairness |
| `SessionTelemetry::attach()` | Future output byte counts, read-to-owner delay, resize, exit, and drain events |
| `InputLatency` | Admission-to-first-observed OS delivery, recorded once per probe |
| `Telemetry` | Fixed-space latency histograms and bounded lifecycle, render, delivery, and recovery traces |
| `Client::telemetry()` | Typed connection lifecycle, generation, negotiation, route health, writer state, and input outcome without identifiers |
| `RemoteTelemetry` | Observed connection transitions, route changes, RTT samples, and the same bounded recorder |

`Session::metrics()` and `Scheduler::metrics()` walk native memory only when requested.
Neither method parses, renders, decompresses, or queries OS processes.
The scheduler aggregate allocates no per-session diagnostic rows.

Resource accounting excludes GPU memory, kernel buffers, allocator overhead, and some native allocations.
It is not total session memory or process RSS.
Scheduler IO and resource sums include current sessions only.
Scheduler service counters include removed sessions.

## Observe a session

```rust
use terminal_engine::{Session, SessionOptions};
use terminal_engine::observability::SessionTelemetry;

let mut session = Session::replay(SessionOptions::default())?;
let telemetry = SessionTelemetry::attach(&mut session, 64)?;
session.feed(b"example output")?;
let counters = telemetry.metrics();
let trace = telemetry.trace();
let resources = session.metrics()?;
# let _ = (counters, trace, resources);
# Ok::<(), terminal_engine::Error>(())
```

The observer never replaces the primary stream sink or recording owner.
It reads output length and discards the borrowed payload immediately.
It does not retain semantic reports, titles, paths, terminal text, exit codes, or session identifiers.
Drop the observer to stop observation.
An observer attached after exit does not reconstruct past lifecycle events.

Output-service latency measures transport read to owner dispatch, before parsing.
It does not measure network delay, parsing completion, presentation, or application responsiveness.
Replay and host-fed output use their existing source timestamps.

## Measure input delivery

Record `Instant::now()` immediately before submitting input.
Pass the successful receipt and that instant to `InputLatency::new()`.
Call `observe()` after transport notifications while the receipt remains pending.
The probe validates the receipt against its session before recording any outcome.

A delivered observation records one latency sample and one delivery event.
Further observations do not count the delivery again.
Partial closure records a closed event without a full-delivery latency sample.
The measurement ends at observation, so it bounds OS delivery latency from above.
It does not prove child consumption or command execution.
Never resend input because a sample, receipt, or trace event is missing.

## Record host-owned work

Use `Telemetry::record_render()` around the renderer operation owned by the host.
Supply the measured operation duration and its actual outcome.
Presentation timing requires evidence from the host's presentation boundary.
The recorder does not infer presentation from parser or scheduler activity.

Use `record_delivery()` for a final delivery outcome.
Use `record_recovery()` for restoration, resynchronization, rejection, or an observed recovery gap.
Record recovery duration from the operation's measured start and finish.
These methods accept only typed outcomes and durations, never snapshots, input IDs, or error messages.
`SessionTelemetry::record()` and `RemoteTelemetry::record()` expose the same recorder for these owner events.

Latency summaries use ten fixed buckets and saturating counters.
`percentile_upper_bound()` returns a histogram bound, not an exact percentile.
The overflow bucket uses the largest observed duration.
Zero samples produce no percentile.
Durations use nanoseconds in serialized records.

Use `merge()` only for disjoint recorder lifetimes or disjoint session aggregates.
Merging repeated cumulative snapshots counts the same work again.

## Trace retention

Choose a capacity from zero through 4096 events when constructing a recorder.
Zero disables event retention but preserves cumulative counters.
When full, the recorder removes the oldest event before inserting a new event.
`dropped_events` and sequence gaps identify missing retained evidence.
Recording allocates no memory after construction.
Exporting a trace allocates a copy bounded by the configured capacity.

Trace timestamps are relative to recorder creation, not wall-clock timestamps.
Traces cannot prove that an event absent from retained history never occurred.
Trace and metrics counters saturate instead of wrapping.

## Observe remote health

Call `Client::telemetry()` for a local snapshot without waiting behind an outstanding command.
Unavailable transport evidence does not mean that the peer disconnected.
Missing command evidence means that another operation owns its lock.
The snapshot is not atomic across connection and command state.

Subscribe to `subscribe_lifecycle()` and `subscribe_route_health()` before inspecting current state.
Feed fresh typed snapshots to `RemoteTelemetry::observe()` when those notifications arrive.
Resubscribe to route-health events after reconnecting.
No timer is needed to discover connection changes.

Each available selected RTT contributes one explicit sample.
Repeated snapshots can sample the same transport estimate.
Unavailable evidence does not create a false route-loss transition.
Transition counts describe observations made by this recorder, not every transition since startup.

The remote projection excludes input UUIDs, peer identities, addresses, and relay URLs.
It adds no remote request or protocol capability and grants no session access.
Read session metrics only through an already-authorized owner.
Do not combine unrelated peers' private diagnostic data to bypass their grants.

## Privacy limits

The public metric and trace types have no arbitrary string or label fields.
They exclude raw errors, configurations, payloads, snapshots, process names, keys, and absolute timestamps.
Counts, durations, lifecycle state, and protocol evidence can still reveal usage patterns.
Apply host consent, retention, and access policy before exporting them.
Do not attach raw recordings or terminal snapshots to routine telemetry.

See [diagnostics](diagnostics.md) for error handling and evidence boundaries.
