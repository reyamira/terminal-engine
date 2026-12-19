# Portable session exchange

Enable the `interchange` feature. It includes `document`, `recording`, and SHA-256 support.

`interchange::Exchange` combines recording, command output, history gaps, semantic timeline, dimensions, metadata, decoded images, and annotations.
The exchange schema version is independent of the crate version.

## Capture and export

```rust
use terminal_engine::interchange::{Disclosure, Exchange, Limits};

// Capture from the existing opt-in recording, document and semantic timeline APIs.
let disclosure = Disclosure {
    recording: true,
    command_output: true,
    semantic_timeline: true,
    ..Disclosure::default()
};
let exchange = Exchange::capture(
    recording.initial_size(),
    Some(&recording),
    Some(&document),
    Some(&timeline),
    disclosure,
    Limits::default(),
)?;
let bytes = exchange.export(disclosure, Limits::default())?;
```

Every disclosure field defaults to false. Export consumes the exchange and removes disallowed categories before serialization.
Command references, boundaries, exit status, availability reasons, and explicit history gaps remain available without command output.
Use `CommandHistory::capture(&session.command_history(), limits)` to attach command and prompt metadata through `exchange.command_history`.
This preserves observed boundaries, parent links, revisions, and durations without serializing process-local clocks.
The engine does not collect command lines.
Annotations can target the session, command output ranges, recording times, semantic revisions, or detached images.
Command ranges use UTF-8 byte offsets. Export removes annotations whose target becomes unavailable.

Input and native snapshots require separate disclosure grants.
Native snapshots can include hidden history, inactive screens, images, and parser continuation.
Raw recording output can include secrets, OSC metadata, markers, and image protocol bytes.
The `images` grant controls detached attachments and pixels acquired from files or shared memory during recording.
Without this grant, export preserves the terminal bytes but removes the acquired pixels. Disable `recording` to remove inline image data.
Category redaction does not search for secrets inside allowed content. It does not guarantee memory erasure.
The redaction report retains prior export omissions. It is informational, not proof from a trusted sender.

## Import and replay

```rust
use std::time::Duration;
use terminal_engine::{SessionOptions, interchange::{Exchange, Limits}};

let exchange = Exchange::import(&bytes, Limits::default())?;
if let Some(recording) = &exchange.recording {
    let replay = recording.replay(Duration::MAX, SessionOptions::default(), Limits::default())?;
    // replay.session has no child process or transport.
}
```

Import checks the version, length, digest, byte budget, counts, ordering, dimensions, image sizes, and annotation references.
Import does not decode native snapshots or grant host permissions.
The caller controls terminal policy during replay. Input events remain inert metadata.
Metadata and semantic observations never run host actions.
Native decoding requires `replay_with_native_trust(..., true, ...)` and a trusted source.
The archive cannot make this trust decision for the host.

Replay uses the initial visible viewport and exact recorded output bytes, including non-UTF-8 bytes.
Recorded resizes preserve both cell and pixel dimensions. Replay does not create background threads or timers.
A replay request starts from the initial state and applies events through the requested position.
Replay caps decoded image storage and scrollback bytes with the supplied limits, while preserving stricter caller limits.
Initial dimensions and every resize must fit the configured column, row, and cell limits.
Native trust can restore the initial native state and continuation when the installed native engine supports its snapshot version.
Portable initial ANSI cannot preserve inactive screens, hidden history, initial images, or partial parser state.
For later output, replay uses the recorded image bytes instead of opening the original file or shared-memory object.
If the archive omits those pixels, replay does not retrieve them from your computer.
Detached RGB and RGBA resources retain pixels and viewport-relative placement data.
Use `Image::capture` inside the existing image-resource visitor. Imported attachments do not read files or shared memory.
Import checks placement layers, nonempty rectangles and source bounds. Recorded transfers and attachments share the image count and byte limits.
With a rendering feature enabled, pass the matching viewport frame, its attachments and capture limits to `RenderableFrame::from_exchange`.
This creates a detached render input for CPU or GPU rendering without opening host resources.

Semantic revisions are preserved as observations. They do not become recording timestamps or establish process identity.
Command references remain document-scoped. An imported history entry does not become a live `Document` entry.

## Format and limits

The envelope contains these consecutive fields:

| Field | Encoding |
| --- | --- |
| Magic | Eight bytes: `TESESS\0\n` |
| Format version | Four-byte little-endian integer: `2` for recorded image transfers, `1` otherwise |
| Payload length | Eight-byte little-endian integer |
| Payload digest | 32 raw SHA-256 bytes |
| Payload | UTF-8 JSON |

The digest covers the exact payload bytes. JSON canonicalization is unnecessary.
SHA-256 detects corruption, not sender identity. An attacker can change the payload and calculate another digest.
Use an authenticated transport or a separately verified signature when sender identity matters.
Unknown versions, truncated payloads, and trailing bytes fail import.
No compression, external references, filesystem operations, or automatic native decoding occur during import.

`Limits` bounds the complete encoded input before JSON decoding.
It also bounds recording events, duration, commands, timeline entries, images, image pixels, annotations, and metadata entries.
Export stops writing when it reaches its byte budget.
JSON allocations and allocator overhead can exceed the encoded byte count. Choose a suitable byte budget for untrusted files.
Collection checks run after bounded JSON decoding. They do not provide a strict allocator quota.
