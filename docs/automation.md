# Headless automation and operations

Use this path to run bounded commands or control sessions without a window.
Enable `automation` for observations and waits. Add `pty` for local process execution.
The default features already include `pty`.

## Start with one command

Run the [execute example](../examples/execute.rs) from a source checkout:

```sh
cargo run --release --locked --features automation --example execute
```

It shows bounded capture, execution status, and final output handling.
Use the operations interface below when your caller needs JSON lines, MCP, or a persistent local socket.

## Run one command

With `pty` and `automation`, pass a `std::process::Command` to
`automation::execute(command, Default::default())`. Each call owns a new PTY.
It does not type into an existing shell. The result includes termination
status, elapsed time, raw merged terminal output and a truncation flag.
Defaults limit capture to 1 MiB and execution to 30 seconds. Output can
contain terminal escape sequences and sensitive text.

For cancellation, call `automation::Execute::start`, share the cancellation
handle with the cancelling thread, then call `run` on the owner thread.

## Automation sequences

Use `automation::Sequence::new(&scheduler, id, timeout)` to chain `expect`, `send` and `expect` under one deadline. A failed step stops later sends. After input, unchanged visible text does not prove that the program responded. A fresh primary prompt requires a new prompt-start marker.

## Commands, observations and updates

Terminal Engine provides Bash, Zsh and Fish execution context hooks under
MIT OR Apache-2.0. Fish also uses Ghostty's MIT integration. Bash uses `--rcfile` and reads
login profiles, but Bash does not set `login_shell` or run its logout file.
Use Bash 4.4 or later with `promptvars` enabled for completion events.
If the Bash profile already installs systemd's OSC 3008 prompt and command
hooks, the engine uses them instead of reporting duplicate contexts.
To check all three shells, run `cargo test --features pty --test shell_integration -- --ignored`.
Set `shell_integration` to `false` for unmodified login-shell startup.
Use `ShellIntegration::for_executable` to discover the bundled hook selection without launching a child. This does not verify its version. `sh` and other unmatched executables receive no bundled hook.
The native-input bundle includes upstream Ghostty source, not just the files
compiled into the engine. Review that archive separately before redistribution.

The hooks use OSC 3008 to delimit shell and command contexts. Bash and Zsh
also report continuation prompts. Fish closes a command scope at the next
prompt. Remote identity and nested activity require explicit reports.
The engine does not guess from prompt text.
For a live PTY, `termination()` reports process exit even when output remains.
Keep servicing the session through the final drain. Terminal intelligence then
closes any remaining command and context after parsing the last shell reports.

Shell integration emits OSC 133 markers. `Session::command_history()` borrows up to 256 commands and 256 primary prompts. Command IDs are session-local. `last_failure()` uses only explicit nonzero exit codes. `duration()` requires both start and end markers. Replay timing measures delivery, not the original process. Use `Intelligence::apply_at` for externally timed events.

`command_output(id)` reads the current primary grid between explicit output-start and command-end markers. It does not copy output into history. Rewrites can change the text. Missing markers, pruned cells and the alternate screen can make output unavailable. Use `ScrollNavigation::Prompt { delta }` for viewport navigation. By default shell journal entries report `command_reported` and `error_reported` instead of command lines or error text. Set `semantic_capture` to `SemanticCapture::Full` only with consent to retain sensitive command and error data.

Sessions also normalize VS Code OSC 633 shell reports. Treat terminal reports
as claims, not proof of process identity, authorization or successful delivery.
`activity_intelligence()` reports current state. `signal_transitions(after)`
reports retained changes, including intermediate states within one parser turn.
Save the signal cursor separately from frame revisions and `events()` cursors.
If retention leaves a gap, obtain a fresh baseline. Never infer a missing event.

Use `automation::Sequence::send_paced` to space literal bytes, or `delay` between
`keyboard` and `mouse` actions. `with_budget` bounds work per poll. When a poll
returns an already due deadline, service other ready work before resuming.
Pacing never extends the sequence timeout.

```rust
# #[cfg(feature = "session")] {
use terminal_engine::{FrameDeltaCursor, Session, SessionOptions};
let mut session = Session::replay(SessionOptions::default())?;
let mut consumer = FrameDeltaCursor::new();
assert!(session.frame_delta(&mut consumer)?.is_reset());
session.feed(b"\x1b]133;C\x07done\x1b]133;D;0\x07")?;
assert_eq!(session.last_command_output()?.as_deref(), Some("done"));
let update = session.frame_delta(&mut consumer)?;
assert!(!update.is_reset());
# }
# Ok::<(), terminal_engine::Error>(())
```

Keep one `FrameDeltaCursor` per consumer. `Session` and `View` return borrowed row replacements or moves, metadata, and changed placements. Apply moves against the previous frame, not against partially updated rows. Only apply a delta when `base` matches the last applied token or is `None` (full replacement). After a lost update, pass the last applied token to `resume_from` before capturing again. Conservative native invalidations can resend whole rows.

With `automation`, use `automation::Wait::new` for current state or `after_input` to require fresh observations. Conditions cover visible text, quiet output, drained exit, revision changes and prompts. `poll` fits a host event loop. Recheck after notifications or the returned deadline. `run` drives the scheduler and forwards all updates to your callback. `cancellation_handle` lets another thread interrupt a blocked wait. Fresh output does not prove that a command succeeded.

Use `Condition::ProgramStatus` for current state and `Condition::SignalAfter`
for a report after a known signal revision. A reported completion can precede
another status in the same read. Combine conditions with `All` or `Any`.
`Idle` measures output inactivity, not application readiness. `Exited` requires
both process exit and final drainage. No condition silently falls back to text.

For cooperating applications, use `SignalCondition::ProgramInContext` to match an exact program ID, explicit scope and reported state. `context_id: None` means the root, not any scope. An application's idle report can define its own readiness contract; terminal silence cannot.

Use `ProgressInContext` for scoped OSC 9;4 progress. Use `AgentStatusInContext` for scoped TAP input or approval requests. Use `AgentTaskProgress` for scoped task-count thresholds. `after_input` requires new relevant reports and rejects restored ancestor evidence. Task-count waits require a new `TaskProgress` field, not merely a status or title patch.

Cooperating applications can create bounded TAP reports with `AgentReport::encode_osc26`. The encoder returns bytes as a string; the application must write them to terminal output. It does not send terminal input or grant permission. See [terminal intelligence](intelligence.md) for the protocol catalog and report example.

When received PTY output still needs parsing, `Wait::after_input`,
`Capture::after_input` and guarded sends return `PendingOutput` before submitting
input. Service the scheduler and check a new observation before acting.
Sequences defer input under their original deadline. These checks distinguish
queued output from new observations, not which command caused the output.

`automation::Subscription` evaluates waits from scheduler updates and deadlines.
Use `automation::Capture` to coordinate an observation with synchronized output.
Treat a safety timeout separately from a program releasing its display hold.

`Scheduler::set_service_time_budget` sets a soft limit. Even a zero slice lets
the first session parse one buffer. Caller deadlines, cancellation and explicit
byte limits still apply. To do finish work only, set `ServiceBudget::bytes` to
`Some(0)`. The automation owner accepts 256 queued
requests by default. Configure `Owner::spawn_with_config` for a different limit.
Check `Owner::statistics` for pressure. A full mailbox is not a stopped owner.

For owned PTYs, set `TransportLimits` with `Session::set_transport_limits`.
Input, spool and output byte ceilings are optional. Zero stops new admission.
Share a `TransportBudget` across sessions with `set_transport_budget` for
aggregate limits. Inspect `transport_diagnostics` before changing the limits.
Spool limits count retained file lengths, including consumed prefixes. A
session releases this capacity when it drains a segment (at most 1 MiB),
rolls back an append or closes the spool. Filesystem block overhead is separate.

Use `Session::capture_output_barrier` and `output_barrier_reached` for already
received output, not future application responses. For an owned PTY,
`send_with_receipt` and `input_delivery` track writes, not child consumption.
An attached transport cannot provide that evidence. Never retry uncertain input.

An accessibility tree describes terminal text and selection. A cooperating
application must supply its own control identities, actions and focus. A missing
provider is not an empty control tree. Never infer buttons from terminal text.

## Optional interfaces

Neither interface changes the dependencies of applications that use only
`terminal-engine`.

`terminal-engine-operations` shares `spawn`, `observe`, `send`, `wait`,
`delivery`, `interact`, `capture`, `diagnostics`, `resize` and `terminate` across interfaces.
Disable default features to embed the contracts and host execution alone.
Select `standalone` for an asynchronous `Client` with its own owner.
Select `cli`, `mcp`, `typescript` or `persistent` for individual adapters.
The executable requires `cli`. Its subcommands depend on the selected features.
`shared-io` enables the engine's sharded transport. The default enables all adapters
and `shared-io`. If the host already owns a `Scheduler`,
use `TerminalOperations` with that scheduler. Service sessions, dispatch requests,
and pass the same update batch to pending operations. Drop finished operations
to release their slots. The default limit is 128 pending operations.

`wait`, `capture` and `interact` expectations use the same `automation::Condition`
representation. For example, use `"exited"` or `{"geometry":{"columns":80,"rows":24}}`.
`send` and `interact` accept an optional revision guard. The owner checks it
before the first input, not when the request enters the queue.

For owned PTYs, inspect input receipts even if the result reports a later
failure. Use `delivery` to check a receipt. A receipt identifies a session
and admitted byte range, not permission to access the session. Do not replay
an interaction after a partial failure.

`Session::diagnostics()` reports owner work, exit and drain state, PTY worker,
queue pressure, byte counts and protocol evidence. It excludes text, command
arguments, paths and process names. `awaiting_activity` means the engine sees
no pending work. It does not mean that the shell is ready for input.
Use `Client::diagnostics().await` for the connection and `Renderer::fallback_diagnostic()`
for renderer decisions. Treat the full renderer error as local debug information.

Signal revisions count observations. Repeated program and progress reports can
advance them without changing the displayed state.

`capture` accepts a wait condition and returns status, snapshot and evidence.
It cannot send input. Check the condition and release evidence before using
a snapshot: a safety timeout is not an explicit release by the application.

Opcon defines the command contracts, including connection-local socket
commands. Inspect them with `schema --surface cli`, `schema --surface mcp`
or `schema --surface socket`. UniFFI calls the engine directly.

Use `manifest --surface cli` (or `mcp` or `socket`) to obtain a projected
contract and fingerprint. Save the trusted identity when generating your
client. Pass it as `--contract-pin JSON` or a JSON-line `contract` field.
Do not learn the expected identity from the server you are checking.
For MCP, put the contract in the call metadata, outside tool arguments.
Start `mcp --require-contract-pin` to reject missing pins as well as mismatches.
Compatibility never substitutes for a permission or a writer claim.

Grant `--allow document` separately for `document_start`, `document_history`,
`document_search`, `document_stop` and `document_clear`. Starting capture
requires `capture_consent: true` and explicit command and byte limits.
On a persistent socket, claim input before changing capture. Disconnecting
does not stop capture. History and search never appear in automatic updates.
Generate bindings with `typescript --surface cli`, `socket` or `mcp`.
`verifyTerminalContract` checks a received identity or manifest. CLI and socket
bindings export `terminalCall`. MCP bindings export `terminalMcpCall`.
Each helper adds the corresponding pin without serializing operation arguments.
Socket manifest discovery works without a local pin. This does not authorize
other requests or establish trust in the identity the server returns.
Use a lossless JSON codec for 64-bit revisions. The CLI uses `executable`
and `session`; MCP uses `program` and `id`. Exposure does not grant authority.

```sh
cargo run -p terminal-engine-operations -- --allow spawn batch <<'EOF'
{"tool":"spawn","arguments":{"executable":"/bin/echo","args":["ready"]}}
{"tool":"wait","arguments":{"condition":"exited","timeout_ms":3000}}
EOF
```

Use `repl` for interactive commands or `mcp` for a single trusted MCP client.
Sessions last only for the host process. Control operations require an explicit
grant. **Granting `spawn` permits arbitrary code execution as the host user.**
Operation permissions do not sandbox programs or isolate clients.

## Keep sessions alive across client disconnects

Start a local host in one terminal. Use a private directory owned by your
user (mode `0700`). The host can create the final directory.

```sh
cargo build -p terminal-engine-operations
target/debug/terminal-engine-operations --allow-control serve --socket "$HOME/.terminal-engine/host.sock"
```

In each client terminal, run:

```sh
target/debug/terminal-engine-operations connect --socket "$HOME/.terminal-engine/host.sock" repl
```

In the first client, enter `spawn --executable /bin/sh`, then `claim`.
In the second, use `list`, `attach --session UUID` and `observe`. Replace
`UUID` with the session ID. Only the input owner can send, resize or terminate.
To transfer control, enter `release` in the first client and `claim` in the
second. Detaching, switching sessions or disconnecting releases ownership.

The socket trusts clients under your user account. All clients share the
host's operation grants. A lease prevents competing input, not access to
terminal contents. Stopping the host closes its sessions. A host restart
does not restore running processes.

## Persistent socket updates and limits

For a persistent Unix host, use `serve --socket PATH` in a private directory.
Run `connect --socket PATH --attach UUID sync` for the full observation.
Pass its cursor as JSON with `sync --cursor JSON` to request subsequent changes.
Apply updates in order. Delete the top-level fields listed in `delta.remove`
when present, then replace the fields in `delta.set`. A full response replaces all state.
A stale cursor can require a full response and never grants input ownership.
Use `claim` on the new connection before sending input. Reconnection requires
the host to remain alive; it does not resurrect a terminated process.

The socket limits each request and response to 1 MiB. If the updates do not
fit, `sync` returns full state. If that also exceeds the limit, it returns
`response_too_large` without a cursor. Keep the previous cursor on error.
An oversized response does not undo an operation. Never retry uncertain input.

The host admits 64 clients and queues up to 16 requests per client.
Queued and active requests share an 8 MiB byte budget. Idle connections have
no deadline. After the first byte, a client has 60 seconds to finish a line.
The host allows 5 seconds to write a reply. Overload or timeout closes the
connection, not the session.

## Related guidance

See [diagnostics and errors](diagnostics.md), [compatibility and stability](compatibility.md), and the [capability index](../README.md).
