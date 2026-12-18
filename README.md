# Terminal Engine

`terminal-engine` combines Ghostty terminal sessions, process transport, independent views, and terminal intelligence in one Rust crate.
Use it inside an application, without a window, or across authenticated remote connections.

## First terminal from crates.io

On Linux or macOS, install Rust 1.96 or newer and Zig 0.17.1.
Run `cargo new first-terminal`. In `first-terminal/Cargo.toml`, add this line under `[dependencies]`:

```toml
terminal-engine = { version = "=1.0.0-rc.2", default-features = false, features = ["session"] }
```

Replace `first-terminal/src/main.rs` with:

```rust
fn main() -> terminal_engine::Result<()> {
    use terminal_engine::{Session, SessionOptions};

    let mut terminal = Session::replay(SessionOptions::default())?;
    terminal.feed(b"building\r\x1b[2Kfinished")?;
    let mut view = terminal.view()?;
    println!("Matches: {}", view.search("finished", None)?.total_matches);
    Ok(())
}
```

Run `cargo run` in `first-terminal`. Expect `Matches: 1` after the terminal replaces the original line.
Replay starts no process. For a live shell, enable `pty` and use `Session::spawn`.
For a command with a deadline and bounded output, enable `pty` and `automation` and use `automation::execute`.
For an existing process, use `Session::attach` with your own transport.

See the [roadmap to 1.0](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/roadmap.md) for planned releases and stability goals.

## Choose a start path

| Capability | Start here | Main feature or package |
| --- | --- | --- |
| Embed sessions and views | [Embedded application guide](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/embedding.md) | `session`, or `pty` for owned processes |
| Run commands without a window | [Headless automation guide](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/automation.md) | `automation` and `pty` |
| Run CLI and MCP clients or a remote host/client pair | [Runnable integrations](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/operations.md) | `terminal-engine-operations`, `terminal-engine-remote` |
| Use a persistent local socket | [Operations interfaces](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/automation.md#optional-interfaces) | `terminal-engine-operations` |
| Connect to remote or container terminals | [Remote guide](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/remote.md) | `terminal-engine-remote`, or `remote` process adapters |
| Share a device service between applications | [Device guide](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/device.md) | Remote crate's `device` feature |
| Keep shells outside the application | [Supervisor guide](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/supervisor.md) | Remote crate's `device` feature |
| Embed sessions in Python | [Python guide](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/python.md) | UniFFI module and native library |
| Embed local PTYs in Node.js | [Native Node.js](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/client-interfaces.md#native-nodejs) | JavaScript wrapper and matching native addon |
| Replay a recording in a browser | [Browser replay](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/client-interfaces.md#browser-replay) | Optional WASM preview |
| Capture screenshots or present views | [Rendering and accessibility](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/rendering.md) | `render-cpu`, `render-gpu`, `accessibility` |
| Record, retain command results, or recover state | [Recording and recovery](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/recording-recovery.md) | `recording`, `document`, `persistence` |
| Read explicit terminal activity reports | [Terminal intelligence](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/intelligence.md) | Pure Rust core, or automatic session tracking |

These links target the matching release. For unreleased changes, read `docs/` in your checkout.
See [runnable examples](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/examples.md) and the [client support tiers](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/compatibility.md#client-support-tiers).
Use path dependencies for unreleased features.
Commands that use `scripts/`, `crates/`, or examples require a checkout or extracted source bundle.

## Build a multi-device environment

Start with the smallest capability that fits your application.

- [Session mobility](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/session-mobility.md) reconnects to a live session. A reference identifies a session, not a credential.
- [Workspaces](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/workspaces.md) group references across hosts. Keep pane layout in the application.
- [Collaboration](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/collaboration.md) coordinates participants and control. Observing a session does not grant write access.
- [Remote execution](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/execution.md) runs host-approved tasks through a separate, opt-in service.
- [Documents](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/documents.md) support queries and updates across retained commands.
- [Session interchange](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/interchange.md) transfers historical data, not a live process or its permissions.
- [Observability](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/observability.md) exposes runtime metrics separately from terminal contents.
- [Client interfaces](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/client-interfaces.md) describe Python and generated client support.

## Run a headless command

Keep all engine packages on the same version:

```toml
[dependencies]
terminal-engine = { version = "=1.0.0-rc.2", features = ["automation"] }
```

Import `Session`, `View`, `Scheduler`, and their core options from `terminal_engine`.
The default build enables `shared-io` (including `pty`), `png`, and `schema`.
Native sessions target Linux and macOS.
Builds require Rust 1.96 or newer and Zig 0.17.1 for Ghostty.
See [build requirements and examples](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/development.md).

From a source checkout, start with one bounded headless command:

```sh
cargo run --release --locked --features automation --example execute
```

The [execute example](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/examples/execute.rs) shows capture limits, execution status, and output handling.
For an application-owned event loop, start with the [embedding guide](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/embedding.md).

### Coordinate multiple sessions

From this checkout, run `cargo run --release --locked --features automation --example workflow`.
Two PTYs run independently. Once both exit and drain, a third receives a guarded notification.
All steps share one deadline. The example checks the receiver's exit status separately.

See [workflows](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/workflows.md) for conditions, event subscriptions and cancellation.
For offline verification, see [execution and replay](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/reproduction.md).

## Features

Disable default features to select a smaller build.
Cargo combines features requested by all dependents.

| Features with `default-features = false` | Capabilities |
| --- | --- |
| None | Pure Rust event tracking, command and prompt history. No Ghostty, Zig or PTY. |
| `schema` | JSON Schema derives for enabled models. |
| `session` | Ghostty, attached and replay sessions, scheduling, views, frame deltas and Kitty graphics. |
| `pty` | Adds local process ownership and shell integration to `session`. Uses dedicated workers without `shared-io`. |
| `png` | Adds automatic PNG decoding to `session`. |
| `accessibility` | Adds screen-reader text and semantic navigation to `session`. |
| `winit` | Translates Winit 0.30 window events for `interaction`. The host retains its event loop, shortcuts and clipboard. |
| `render-cpu` | CPU screenshots with cosmic-text and tiny-skia. No WGPU or display required. |
| `render-gpu` | Portable glyphon rendering on a WGPU 31 device and queue supplied by the caller. |
| `vulkan-interop` | Linux Vulkan DMA-BUF import and export with explicit fences. No terminal session or Zig required. |
| `automation` | Adds observation and waits to `session`. Does not require local process ownership. |
| `recording` | Adds session capture, timed playback, seeking and asciicast exchange to `session`. |
| `document` | Adds opt-in, bounded command history and historical output to `recording`. |
| `interchange` | Adds versioned session import and export with integrity checks to `document`. |
| `history-store` | Adds private, durable command results to `document` on Unix. |
| `recognition` | Adds content detection for text and terminal cells to `session`. |
| `persistence` | Adds compressed, versioned checkpoints and recovery to `session`. |
| `native-offscreen` | Adds native Ghostty EGL texture and DMA-BUF output to `png` on Linux x86-64 GNU. |
| `shared-io` | Selects adaptive kernel-backed sharding for owned PTYs. Enables `pty`. |

For remote terminals with a synchronous UI, enable `driver` on `terminal-engine-remote`.
The driver moves network work off the UI thread and keeps views with their local owner.
Use the `device` feature as well for broker connections.

## Diagnostics and errors

Match `terminal_engine::Error::kind()` for decisions. Use its display text for human diagnostics, not error classification.
Automation, persistence, remote clients, and bindings retain their own errors for deadlines, cancellation, recovery, and uncertain delivery.
See [diagnostics and error guidance](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/diagnostics.md) for each interface.

A process exit can precede final output drain.
An input receipt proves transport delivery, not application consumption or command success.
Never retry uncertain input automatically.
Terminal reports and detected links are untrusted data, not authorization.

Diagnostics exclude terminal text where documented. Recordings, snapshots, command history, and raw error messages can contain secrets.
Keep those artifacts separate from shareable diagnostics.

## Compatibility and stability

The project is pre-1.0. Incompatible public API changes require a minor version bump.
Patch releases preserve the public API contract.
Native checkpoints need compatible native builds and trusted input.
A restored checkpoint does not restore a running process.
Protocol support, operation grants, and writer ownership remain separate checks.
See the [compatibility policy](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/compatibility.md) before upgrading or generating clients.

## Source distribution and releases

All eight workspace packages target `1.0.0-rc.2`. Source bundles support offline builds.
The native packages use `terminal-engine-vt` and `terminal-engine-vt-sys`.
The patched renderer uses `terminal-engine-glyphon`; the optional Linux transport uses `terminal-engine-render-interop`.
Exact sibling versions prevent accidental substitution. Rust import names stay unchanged.
Consumers need no workspace `[patch]`.

See [distribution and release preparation](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/distribution.md) for source archives, Python wheels, consumer checks, and registry releases.
See [performance checks](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/performance.md) for scoped measurements and their limits.
See the [rendering parity audit](https://github.com/reyamira/terminal-engine/blob/v1.0.0-rc.2/docs/rendering-parity.md) before replacing a native renderer.

## License

Licensed under either the MIT license or Apache License, Version 2.0, at your option.
Bundled components retain their own licenses and notices.
