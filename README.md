# terminal-intelligence

Track what a shell or program explicitly reports in a terminal session. The library turns ordered events into a bounded snapshot. It does not parse a terminal byte stream, open a PTY, or depend on a terminal emulator.

```toml
[dependencies]
terminal-intelligence = "0.1.0"
```

Use one `Intelligence` per session. Map terminal callbacks to `Event` values in stream order. Read a snapshot when `apply` returns `true`, or compare `revision()` before and after a batch.

```rust
use terminal_intelligence::{Event, Intelligence, ShellPhase};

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

Snapshots support Serde. Enable the `schema` feature for `schemars::JsonSchema`.

## License

Licensed under either the MIT license or Apache License, Version 2.0, at your option.
