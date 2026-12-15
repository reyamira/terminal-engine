# Terminal Engine

`terminal-engine` combines Ghostty sessions, process transport, independent views and terminal intelligence in one crate. Existing users of the published `terminal-intelligence` 0.1.0 can continue using it without Ghostty.

## Embed the engine

Use a path dependency on the repository root. Keep the workspace together: the engine uses its matching native bindings. Do not link a second Ghostty build into the same binary.

```toml
[dependencies]
terminal-engine = { path = "../terminal-engine" }
```

Choose the owner of the stream:

- `Session::spawn` starts a login shell. `spawn_command` runs a supplied `std::process::Command` with its arguments, without adding shell hooks. Use `Scheduler::wait` and `service` to drive sessions, or integrate `set_waker`, `tick`, and `next_deadline` into the host event loop. For a final screen, wait for both exit and drained output.
- `Session::attach` leaves the process with the host. Implement `HostTransport` for ordered writes and resize. Call `feed` for output, then `finish_attached` after the last bytes. Writes run synchronously; queue them without blocking the owner thread. See `tests/host.rs`.
- `Session::replay` and `Session::restore` do not start a process or send replies. A snapshot preserves VT state, not intelligence claims, session identity, input authority or a running program. Use trusted snapshots from a compatible native build. A reviewed file-pinned restart through `Session::resume` creates a new Linux process.

Each `View` starts from a native snapshot and consumes subsequent output independently. Each costs another terminal state and parser. Scrolling, search and selection stay local. Views never open new file-backed or shared-memory images. The primary session also disables these accesses and OSC clipboard access by default.

Set explicit scrollback, image and event limits for untrusted streams. By default, scrollback and images have no configured cap and the event journal uses an anonymous file. `event_retention: Some(0)` disables journal retention without disabling intelligence. Event payloads and snapshots can contain sensitive text.

### Build and examples

The engine targets Linux and macOS. Use Rust 1.96 or newer, Zig 0.17.x, `curl` and `tar`. Install ncurses `tic` for embedded Ghostty terminfo. Without it the engine uses `xterm-256color`. Cold builds fetch pinned Ghostty sources and Zig dependencies. `GHOSTTY_SOURCE_ARCHIVE` can point to the pinned archive and `GHOSTTY_ZIG_SYSTEM_DIR` to a prepared Zig package directory.

```sh
cargo run -p terminal-engine --example replay
cargo run -p terminal-engine --example live
cargo run -p terminal-engine --example ingest
EGL_PLATFORM=surfaceless cargo run -p terminal-engine --features gpu-experiment --example gpu
```

The optional GPU build requires native Linux x86_64 GNU, EGL, desktop OpenGL 4.3+, GBM, Fontconfig, FreeType and HarfBuzz. See `crates/native/libghostty-vt-sys/README.md` for build and redistribution requirements.

The unpublished engine adapts Gizmo's terminal core and native bindings. Keep the original `UPSTREAM`, `LICENSE`, native notices, and `resources/ghostty/NOTICE.txt` with their sources. The license below applies to the standalone intelligence package, not every bundled component.

## Terminal intelligence

`Session::intelligence()` tracks reports automatically. To process events directly, import the types from `terminal_engine` instead of `terminal_intelligence`. Replace the standalone dependency when you migrate.

Use one `Intelligence` per session. Map terminal callbacks to `Event` values in stream order. Read a snapshot when `apply` returns `true`, or compare `revision()` before and after a batch.

`Intelligence::snapshot()` and `Session::intelligence()` both return `TerminalIntelligence`. Only the session sets `replay` and queries the foreground process. Use `Session::activity_intelligence()` to skip that query.

```rust
use terminal_engine::{Event, Intelligence, ShellPhase};

let mut session = Intelligence::default();
for (phase, exit_code) in [
    (ShellPhase::CommandEnd, Some(7)),
    (ShellPhase::PromptStart, None),
] {
    session.apply(Event::Shell {
        phase, exit_code, prompt_kind: None,
        command_reported: false, error_reported: false,
    });
}
let state = session.snapshot();
assert_eq!(state.shell.unwrap().phase, ShellPhase::PromptStart);
assert_eq!(state.last_command.unwrap().exit_code, Some(7));
assert!(state.process.is_none());
```

## What the snapshot means

- `shell` is the latest shell marker. `last_command` retains the most recent explicit command end and its revision until another end or a full reset. A prompt alone does not prove completion.
- `programs` contains up to 256 decoded OSC 7501 reports. Each report replaces its record. A missing app name inherits from the nearest ancestor. Clearing an ID clears its subtree. A new record evicts the least recently updated record when the table is full.
- `progress` tracks OSC 9;4 separately. `Acknowledge` clears completed and failed program reports, bells and notifications. It does not clear an active task.
- `Context` and `Agent` accept complete OSC 3008 and OSC 26 bodies, respectively. Omit the prefix and terminator. Discard truncated or cancelled sequences before calling `apply`. The library rejects bodies over 16 KiB.
- `Exited` is a process observation from the host, not a command result. A full reset preserves that observation and the execution context stack. Create a new instance when replacing a session.

Terminal reports are untrusted. Never use them as permission, verified identity, or proof that an action succeeded. Silence is not a status. The API does not request command lines. Display fields, paths and reported identifiers can still contain sensitive information.

Snapshots support Serde and `schemars::JsonSchema`.

## Intelligence code license

Licensed under either the MIT license or Apache License, Version 2.0, at your option.
