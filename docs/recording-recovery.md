# Recording, command history, and recovery

Use `recording` for playback, `document` for command results, and `persistence` for terminal-state checkpoints.
Use `history-store` for durable command results on Unix.
These capabilities do not restore a running process.
For a separate live process owner, use the [supervisor](supervisor.md).

## Start with bounded retention

Set event and byte limits before recording or document capture.
Keep raw output private, even when input capture is disabled.
For storage and recovery decisions, inspect the status objects described below.

## Capture and playback

For incremental capture, install a `stream::Sink` with `Session::start_stream`.
Its callback borrows the bytes synchronously. Do not block or re-enter the session.
Raw output can include secrets. `stream::Options` disables client input and replies
unless you enable each separately. `feed_at` accepts the host's original read time.
Use event sequence numbers for order, not timestamps. Transport acceptance does
not prove a process consumed the bytes. A sink error stops capture; do not resend
an action that may already have reached the transport.

Input events distinguish raw bytes, keyboard, mouse, focus and paste. Shell
reports follow `semantic_capture`. Set `stream::Options::delivery` to observe
completed write counts, including redacted bytes. Owned PTYs coalesce counts
between service calls. Attached hosts call `report_attached_delivery` after
actual writes. Neither event proves that the application read the bytes.

The `recording` feature adds `stream::JsonLines::new(writer)` for incremental
output without retaining the timeline. Each line includes a sequence, signed
time offset in microseconds, and event kind. Byte events use padded base64.
Call `stop_stream` to flush. This event log is not an asciicast or seekable
recording. The host owns storage, durability and recovery of incomplete lines.

Choose `JournalOptions::durability` for file recordings:

- `EveryFrame` (default): the worker synchronizes each frame before writing another.
- `GroupCommit { max_frames, max_bytes }`: synchronize frames already queued together, without waiting for more.
  An individual frame larger than the group byte limit gets its own group.
- `OnFlush`: synchronize only at explicit barriers or closure. A crash can lose all writes since the last successful barrier.

Queue admission never proves durability. A crash can lose queued frames under every policy.
Use a successful explicit flush or stop before reporting that data is durable.
Changing the policy does not change the file format or increase queue limits.

For crash recovery, `start_durable_recording` writes a new private journal.
Its bounded queue stops on overflow instead of blocking terminal work.
Check the returned handle for failures. `flush` waits for durability;
`stop_stream` ends the journal. Use `start_recording_to` for a synchronous
writer of your own. Input and replies require separate consent.

Read trusted files with `recording::JournalRecovery::read`. It reports a
missing stop or an incomplete final frame separately from invalid data.
`Playback::from_shared` lets observers share one immutable recording.
Replay never sends captured input, pointer metadata or replies to a process.

Playback and asciicast import disable image file, temporary-file and shared-memory access.
This also applies to document replay, seeks and imports that permit native snapshots.
Native snapshot trust permits decoding, not access to host resources from recorded output.

Raw `Session::snapshot()` bytes contain only native VT state. To resume parsing
across a split OSC 26, 3008 or 633 terminator, also capture `checkpoint_continuation()`
at the same boundary and use `restore_with_continuation`. Recording checkpoints
and `persistence::Checkpoint::capture` do this automatically. `applied_bytes()`
counts parsed output, not queued output or acknowledged replies. Host replay
metadata is opaque and defaults to a 16 KiB limit. Do not store credentials or permissions.

Trusted producers can select `CheckpointContinuationLimits::max_replay_state_bytes`
with `with_replay_state_with_limits`. Direct readers can use
`CheckpointContinuation::deserialize_with_limits`; ordinary Serde decoding keeps the default.
`continuation.limits()` reports the effective producer or reader policy.
The policy is not serialized and cannot be changed by checkpoint data.
Parser continuation retains its separate 16 KiB safety bound.

Enable `recording` to capture a session from its current state.
`start_recording` keeps the timeline and seek checkpoints in memory without a limit.
Use `start_recording_with_limits` to bound retained heap capacity and event count.
Construct `RetentionLimits` with `RetentionLimits::new(max_events, max_heap_bytes)`; both bounds remain explicit.
The budget does not cap temporary snapshot memory or process RSS.
If the initial snapshot cannot fit, capture fails to start.
After an automatic stop, `recording_status()` returns `Some(status)` with the
reason in `status.stopped`. Call `stop_recording()` to take the replayable prefix.
The session continues.

```rust
# #[cfg(feature = "recording")] {
use terminal_engine::{recording::{Playback, Options, RetentionLimits}, Session, SessionOptions};
let mut session = Session::replay(SessionOptions::default())?;
session.start_recording_with_limits(
    Options::default(),
    RetentionLimits::new(100_000, 64 * 1024 * 1024),
)?;
session.feed(b"first line\r\n")?;
session.resize(100, 30, 8, 16)?;
let recording = session.stop_recording().unwrap();
let end = recording.duration();
let mut playback = Playback::new(recording, SessionOptions::default())?;
playback.seek(end)?;
assert_eq!(playback.session().info().columns, 100);
# }
# Ok::<(), terminal_engine::Error>(())
```

`recording::Options::record_input` defaults to false. Obtain consent before enabling it. Output can still contain secrets, including echoed input. Playback never sends recorded input to a process. Use `play`, `next_deadline`, `tick`, `pause` and `set_speed` to drive playback from an event loop.

Use `to_asciicast` and `from_asciicast` for portable exchange. Default exports start with the visible viewport, not prior hidden history. They include subsequent output and cannot preserve unfinished escape sequences. Native snapshot extensions can include hidden history. Enable native import only for trusted recordings.

## Recovery and retention

With `persistence`, capture `persistence::Metadata` with the host's Unix timestamp in milliseconds. Pass it to `persistence::Checkpoint::capture`. Store the returned bytes before using that decoded checkpoint as the next incremental base.

Use `Checkpoint::capture_with_replay_state` to include opaque host metadata.
Set `persistence::Options::limits.continuation` for capture and encoding.
Set the matching `persistence::Limits::continuation` when decoding or recovering.
Raise `max_metadata_bytes` and `max_envelope_bytes` separately when the serialized JSON needs more space.
All limits still apply; a zero replay-state limit rejects nonempty host metadata.
Larger metadata limits do not enable capture or restore process authority.

Pass one session's checkpoints to `persistence::recover` in chronological order. Inspect the diagnostics before restoring the latest intact snapshot. `persistence::Retention::plan` accounts for dependencies between checkpoints when applying age, count and size limits.

Restore only trusted snapshots. SHA-256 detects corruption but cannot authenticate the writer. The host controls storage, permissions, encryption and restart. Restoration creates a replay session, never a running process.

### Storage failure and restart

Treat a journal write or synchronization failure as permanent for that writer.
Do not retry input or append to the failed journal.
The terminal can continue after capture stops.
Release disk space before starting a new journal with a new path.

After reopening a failed journal, inspect `status` and `valid_bytes`.
`Open` means EOF occurred between frames without a stop.
`IncompleteTail` means recovery discarded an unfinished final length or payload.
Malformed complete frames fail recovery instead of silently losing events.
Journal version 1 and recording JSON have no checksum.
They cannot detect every valid-JSON byte change.

Save the recovered recording with `to_json` for playback.
To continue capture, seek playback to its end and start a new journal from that replay session.
This preserves terminal state, not the former process, transport or input authority.
Keep the original journal for diagnosis until the recovered recording is stored safely.

For checkpoints, write a new temporary file, synchronize it, rename it atomically, then synchronize its parent directory.
Keep the previous durable checkpoint until the replacement is durable.
Never use an unwritten or partially written checkpoint as an incremental base.
Recovery can retain an earlier intact checkpoint when a later write is incomplete.
The engine does not write checkpoint files.

### Upgrade checks

Envelope recovery supports checkpoint versions 1 and 2.
Native recording JSON supports versions 1 and 2; journal recovery supports version 1.
Native build identity must still match.
Rebasing an envelope or saving recording JSON does not convert an incompatible native snapshot.
Trusted checkpoint restoration applies current host policy.
Recorded playback instead disables image host-resource access.

The released producer manifests under `scripts/fixtures/` pin exact crates.io versions.
Both producers share one scenario and the stored `0.8.0` format fixtures.
The `0.9.0` producer creates fresh artifacts without duplicate stored fixtures.
Set `TERMINAL_ENGINE_RELEASE_FIXTURES` to their directory when running the compatibility tests.
Producer identity and hashes are recorded in `tests/fixtures/persistence/0.8.0/provenance.json`.

Disk-exhaustion tests are opt-in.
Run them only with `TERMINAL_ENGINE_ENOSPC_DIR` on a private, bounded filesystem.
A 64 KiB private tmpfs gives real `ENOSPC` without filling host storage.
The tests cover durable-prefix recovery and restart for all journal durability policies.
They also check that a failed checkpoint replacement leaves the previous durable checkpoint intact.

## Finding commands and content

`search_commands` searches retained command output for a case-sensitive literal. Use `previous_command`, `next_command`, `previous_failure` and `next_failure` to navigate history. `scroll_to_command` and `scroll_to_prompt` need retained grid positions. A history record can outlive its cells.

With `recognition`, use `detect_at(column, row)` on a session or view. Treat links, paths, source locations, diagnostics, stack traces, Git references and network addresses as untrusted text. The engine never opens a detected target.

## Command documents and live clients

`0.1.3` introduced documents, reattachment and the interaction controller.
Enable `document` to retain output at explicit command boundaries, before later
screen changes overwrite it. This is separate from searching the current grid.
Use `document::Options` to bound command count, retained bytes and individual
outputs. Missing evidence is not empty output. Treat exports as sensitive:
output can contain echoed secrets, and optional screen snapshots include scrollback.
`Document::search` returns a lazy iterator. Use `.take(n)` to limit results.
When importing a recording, inspect `document.gaps()`. `started_mid_command`
means the recording missed a command's start. `initial_state_unknown` means
the recording lacks the evidence needed to tell.

Call `session.set_document_capture(false)` before private output. This withholds
the whole active command. After `set_document_capture(true)`, the document
accepts only output it can verify against fresh plain text. Cursor motion or
formatting can make output unavailable. Screen snapshots stay off for the rest
of that document. A pause does not erase older entries, hide the live grid,
or pause a separate recording.

For durable history, open `document::Archive` with a trusted local path and
`document::ArchiveLimits`. Call `session.start_archived_document(options, &archive)`
instead of `start_document`. Keep the archive handle outside the session.
It queues command results without writing to disk on the parser thread.
Private commands, native snapshots, raw keystrokes and writer leases are excluded.
Output can still include echoed secrets. The database is not encrypted.

Check `archive.status()` for disk failures or queue exhaustion. A failure stops
capture on that archive, not the terminal. Call `archive.flush()` off the event
loop before shutdown. Only committed records survive an abrupt stop.
Reopen the archive and use `archive.page(0, 100)` to read retained records.
Pass the last cursor to read the next page. Retention applies across sessions
and restarts, not to each session separately. Clearing a live document does
not delete previously saved results.

With `session`, keep an `attachment::AttachmentRegistry` beside the host's
scheduler. Disconnect clients without dropping their sessions. Authorize a
client before issuing a writer lease. Validate the lease on every input event.
Use a separate `interaction::InteractionController` for each client and target.
Views are read-only. The host decides whether to open a link or access a
clipboard and delivers drag deadlines from `next_deadline()`.
After each writer change, send a new `Focus(true)` event before input.
If bracketed paste mode changes before approval, `DecidePaste` returns
`ReviewPaste` with a new token instead of sending bytes. Review it again.

```rust
# #[cfg(feature = "document")] {
use std::{num::NonZeroUsize, time::Instant};
use terminal_engine::{Session, SessionOptions, attachment::AttachmentRegistry,
    document, interaction::{InteractionController, InteractionEvent, InteractionTarget,
                            InteractionEffect, IgnoreReason}};

let mut session = Session::replay(SessionOptions::default())?;
let id = session.id();
session.start_document(document::Options::default())?;
let mut clients = AttachmentRegistry::<String, String>::new(NonZeroUsize::new(16).unwrap());
clients.insert(id, String::new());
let first = clients.attach(id)?;
let lease = clients.claim_writer(&first)?;
let mut controller = InteractionController::for_session(&session);
clients.disconnect(&first)?;

// The host keeps processing output even while no frontend is connected.
session.feed(b"\x1b]133;C\x07ready\x1b]133;D;0\x07\x1b[2J")?;
let history = session.stop_document().unwrap();
let hit = history.search("ready").next().unwrap();
let output = history.resolve(hit.reference).unwrap();
clients.publish(id, output.to_owned(), output.to_owned())?;
let second = clients.attach(id)?;
assert!(matches!(clients.sync(&second, None)?,
    terminal_engine::attachment::StateSync::Full { state, .. } if state == "ready"));
let result = controller.handle_with_lease(InteractionTarget::Session(&mut session),
    InteractionEvent::CommitText("stale".into()), Instant::now(), &clients, &lease)?;
assert!(matches!(result, InteractionEffect::Ignored(IgnoreReason::ReadOnly)));
# }
# Ok::<(), Box<dyn std::error::Error>>(())
```

The controller tracks held keys, extra pointer buttons and fractional
two-axis scrolling. Revoke input on the old controller before transferring
ownership. An observer can select and search without writing to the session.

## Related guidance

See [diagnostics and errors](diagnostics.md), [compatibility and stability](compatibility.md), and the [capability index](../README.md).
