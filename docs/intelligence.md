# Terminal intelligence

The engine records explicit protocol and host evidence. It does not classify applications from screen text, silence, titles or command names.

Use one `Intelligence` per session. Map complete terminal callbacks to `Event` values in stream order. Read `snapshot()` when `apply()` returns `true`, or compare `revision()` after a batch.

`Session` does this automatically. Both `Intelligence::snapshot()` and `Session::intelligence()` return `TerminalIntelligence`. Only a session sets `replay` and queries the current foreground process. Use `Session::activity_intelligence()` to omit that process query.

When migrating from the standalone crate, import the types from `terminal_engine` instead of `terminal_intelligence`.

## Evidence sources

| Source | Recorded evidence | Limits |
| --- | --- | --- |
| OSC 133 | Prompt kinds, input/output boundaries, explicit command status, prompt metadata | A new prompt does not prove command completion. |
| OSC 633 | A/B/C/D boundaries, E command presence, Cwd/IsWindows/HasRichCommandDetection properties | Command text needs full capture. Properties are child reports, not host configuration. |
| OSC 7 | Reported working-directory text | A path or hostname does not establish process identity or a remote connection. |
| OSC 3008 | Explicit ordered execution scopes, scope metadata and command-context exits | Scopes are not an OS process tree or an authorization chain. |
| OSC 7501 | Program state, blocked reason, progress and display metadata | These are program claims, not verified work results. |
| OSC 9;4 | Progress state and percentage | Removal, pause and error are not successful completion. |
| OSC 26 | Agent identity claims, status, task list and task progress | Reports cannot approve actions or establish trusted identity. |
| Native VT modes | Alternate screen, mouse tracking, bracketed paste, focus reports, cursor keys and keypad modes | Modes describe negotiated behavior, not application identity or readiness. |
| Host lifecycle | Session mode, process exit and on-demand foreground group | Process exit does not supply a shell command result. |

The bundled Bash and Zsh integrations emit shell, command, prompt and directory reports. The Fish supplement adds OSC 3008 scopes to Ghostty's Fish integration. Existing systemd Bash context hooks remain in place to avoid duplicate scopes. The engine does not inspect command arguments for these reports.

Nested shells and remote applications need their own explicit reports. Starting `ssh`, changing a title, or entering the alternate screen does not create a remote context.

## What the snapshot means

- `shell` is the latest shell marker in the current reported shell scope. `last_command` retains the latest explicit command end until another end or a reset.
- `programs` contains at most 256 decoded OSC 7501 reports. Each report replaces its global ID. `context_id` records its explicit execution scope. Missing application names inherit only from reported ancestors in that same scope.
- Clearing a program ID clears its subtree. A full table evicts the least recently updated program.
- `progress` tracks OSC 9;4 separately. `context_id` identifies its explicit execution scope. Ending a child scope removes its progress and restores a retained ancestor report.
- `application` contains the latest native VT mode sample. It does not require timeline retention. Samples can combine changes within one output batch.
- `contexts` contains explicit OSC 3008 scopes, from outermost to active. `active_context()`, `context(id)` and `remote_context()` inspect those reports without inference.
- `agent` contains the effective OSC 26 report. Nested reports cannot patch their ancestor's metadata. Closing a child scope restores retained ancestor metadata.
- `agent.status_revision` identifies the latest explicit status report. Repeated valid status reports remain observable. A title or detail patch does not refresh status evidence.
- `agent.task_progress_revision` identifies the latest explicit task-count report. Status, title and detail updates do not refresh task progress.
- `capabilities` records accepted protocol observations for the session lifetime. `Unknown` means no evidence; it does not mean unsupported.
- `Acknowledge` clears completed and failed program reports, bells and notifications. It does not clear an active task.
- `Exited` is a host process observation. A reset preserves this observation, protocol evidence and the execution-context stack. Use a new instance for a replacement session.

`Context` and `Agent` accept complete OSC bodies without the introducer or terminator. Discard truncated or cancelled sequences before calling `apply()`. The library rejects bodies over 16 KiB.

All reports remain untrusted. Never use them as permissions, verified identity, or proof that an external action succeeded. Display fields, paths and identifiers can contain sensitive information.

Snapshots support Serde. Enable `schema` for `schemars::JsonSchema`.

## Capability discovery and agent reports

`SIGNAL_PROTOCOLS` lists normalized intelligence protocols. `SignalProtocol::osc()` returns the OSC command number. `capabilities.evidence(protocol)` reports accepted child observations separately.

Decoder support does not prove child support. Neither capability discovery nor protocol queries grant permission. Local discovery does not send terminal input.

`ShellIntegration::for_executable(path)` selects the same bundled hook as the PTY launcher. It uses the executable basename. It does not inspect executable identity or version. Bash needs 4.4 or later; the known macOS system Bash path is excluded. Other shells can supply explicit protocol reports without bundled hooks.

Cooperating agents can use `AgentReport::encode_osc26()` to create a bounded TAP patch:

```rust
use terminal_engine::{AgentReport, AgentStatus, AgentTaskProgress};

let report = AgentReport {
    code_agent: "worker",
    session_id: Some("task-session"),
    status: Some(AgentStatus::AwaitingInput),
    task_progress: Some(AgentTaskProgress { done: 2, total: 3 }),
    detail: Some("Select the next task"),
};
let sequence = report.encode_osc26()?;
// Write sequence to the application's terminal output, not terminal input.
# Ok::<(), terminal_engine::AgentReportError>(())
```

The encoder does not send bytes. It rejects invalid identities, unsafe display text and invalid counts.
The 16 KiB limit includes `26;` and the encoded fields, but excludes the OSC introducer and terminator.
Delimiters in text become base64 data. Missing fields leave existing metadata unchanged. Empty optional strings clear their fields. Resume methods, executable commands and permission claims are not encoded.

`AgentReport::encode_osc26_with_metadata` also accepts `AgentReportMetadata`.
It encodes session titles, project folders, work trees, modes and newline-separated task labels.
These are existing TAP fields. Metadata updates do not refresh status or task-count evidence.
Task labels have a combined limit of 4096 UTF-8 bytes and 256 entries.

## Application readiness and responses

Cooperating applications can use `ProgramReport` to emit the existing [OSC 7501 protocol](https://www.superlogical.com/rex/docs/build/program-status).
Each report replaces its program record. Repeat any application name, title or message that must remain available.

```rust
use terminal_engine::{BlockedKind, ProgramReport, ProgramState};

let mut report = ProgramReport::new("worker/question", ProgramState::Blocked);
report.app = "worker";
report.kind = Some(BlockedKind::Question);
report.message = "Which task should run next?";
let sequence = report.encode_osc7501()?;
// Write sequence to terminal output.
# Ok::<(), terminal_engine::ProgramReportError>(())
```

Use `Idle` for a reported wait for the next instruction.
Use `Blocked` with `Question`, `Permission` or `Auth` for an explicit request.
Use `Working`, `Done` or `Error` for the application's reported response state.
These states do not verify work, grant approval or define input bytes.
The caller must choose the response and use the application's normal input interface.

The encoder rejects malformed identities, unsafe text and fields that the state cannot carry.
Titles have a 192-byte decoded limit. Messages have a 2048-byte decoded limit.
Text uses base64, so delimiters cannot inject fields.
`ProgramReport::encode_clear_osc7501(id)` clears one record and its descendants.
An empty ID clears all program records.

Standalone owners can apply `report.event()?` to `Intelligence` without parsing terminal bytes.
Native sessions consume the encoded sequence through the existing terminal callbacks.
`TerminalIntelligence::program_in_context` borrows one exact program and scope without allocating.


## Commands and relationships

`command_history()` retains bounded command and primary-prompt metadata. It does not retain command lines, output, directory text or titles.

A command has a session-local `CommandId`. Its optional `prompt_id` links an observed primary prompt. Its optional `parent_id` links an active command in an explicitly reported ancestor shell. Missing shell scopes never produce guessed relationships.

Nested shell markers update the nested shell's command. They do not complete the parent command. When the nested shell ends, `active_command()` selects the surviving parent command.

`CommandBoundary::CommandEnd` records an explicit completion. `PromptStart`, `ContextExit` and `ProcessExit` close incomplete records without inventing an exit status. `duration()` requires explicit start and end markers in monotonic order.

`latest_command()` and `last_completed_command()` follow observation order. Command navigation follows ID order. A parent can complete after a later-created child.

History defaults to 256 commands and 256 primary prompts. `IntelligenceRetention` sets independent command, prompt, signal and timeline capacities. IDs are not reused after reset. Related records can be evicted, so an ID does not guarantee permanent retention.

`parent_context(id)` and `context_ancestors(id)` borrow explicit scope relationships. Unknown IDs return `None`. `parent_program(id)` finds the nearest retained slash-path ancestor in the same execution scope. Missing ancestors remain missing. These methods do not allocate or infer OS relationships.

Use `Session::command_output(id)` for retained native output anchors. Output is unavailable when the required screen data or boundaries are missing. A parent shell command's output can include its nested application's terminal output.

## Structured history

Set `SessionOptions::intelligence_retention` before launch, or call `Session::set_intelligence_retention` to change the budgets. `Session::intelligence_retention` reports the effective policy. Standalone state provides `Intelligence::with_retention_policy`, `set_retention_policy` and `retention_policy`.

All capacities accept host-selected values without an upper clamp. Storage grows only as observations arrive. Zero disables that history and releases its retained entries. Active commands remain until closure, even above the command budget. Explicit shell-scope depth bounds this extra lifecycle evidence. Reset preserves budgets and session-local ID order.

`latest_command()` still exposes the current command observation when command history is disabled. This preserves lifecycle evidence for document capture and timelines without retaining completed command history.

The timeline defaults to disabled. Call `session.set_semantic_timeline_capacity(256)` before processing output to enable it separately. Retention budgets do not change capture consent, grants or protocol payload limits.

Read `session.semantic_timeline(0)`, then retain `next_revision` for the next read. Entries contain sources, explicit context IDs, command relationships and structured observations. They do not contain command lines or output bytes. Reports can still contain sensitive metadata.

The timeline cursor is independent of signal and frame revisions. `gap` means observations were disabled, cleared or evicted. Increasing capacity cannot recover omitted evidence.

`signal_transitions(after_revision)` retains a separate bounded signal journal. It includes transient protocol reports and native mode samples. Consumers must handle retention gaps.

Native modes are sampled after output batches. Intermediate mode changes within one batch may not appear separately. Neither timeline capture nor a VT checkpoint creates missing lifecycle evidence.

## Interactive waits

Automation waits use scheduler notifications and deadlines, not periodic discovery.

- Use `SignalCondition::IdentifiedCommandCompleted` for one command with explicit start and end evidence.
- Use `FreshPrompt` for a primary prompt. An input-start marker can preserve primary-prompt evidence, but cannot create it after a continuation prompt.
- Use `ProgressCompleted` for a normal, explicit 100-percent report. Clearing progress does not complete it.
- Use `ProgramStatus` with `Blocked` and an explicit blocked kind for reported permission, question or authentication waits.
- Use `AgentStatus` with `AwaitingInput` or `AwaitingApproval` for explicit OSC 26 status. `code_agent` optionally selects an exact agent kind.
- Use `ProgramInContext`, `ProgressInContext` and `AgentStatusInContext` to select an exact explicit scope. `context_id: None` selects only the root.
- Use `AgentTaskProgress` to select an agent, scope and minimum reported whole percentage. Fresh waits require a new task-count report, not another metadata update.
- Use `Condition::Mode` for exact current VT modes. Do not interpret an alternate screen or mouse tracking as an input request.

`SignalState` checks current evidence. `SignalAfter` can match a transient retained observation. `Wait::after_input` requires relevant fresh evidence rather than a stale pre-input report. A transient matching status followed by a different current status cannot satisfy a current-state wait.

Use `SignalCondition::current_after(cursor)` for a fresh current report without sending input.
It returns an ordinary `Condition` and composes with workflow waits.
For example, select `ProgramInContext` with `Idle` for an application's explicit readiness contract.
Then use `Wait::after_input` with `Done`, `Blocked` or a selected TAP status for its response.
A matching report from another scope cannot refresh the current program.
`Condition::Fresh` propagates its cursor through `All`, `Any` and `Not` to structured `SignalState` predicates.
An unrelated signal cannot refresh those predicates.

Unknown evidence remains unknown under negation. A signal-history gap is an error, not a successful match. Freshness does not prove that input caused a report. An approval report never grants permission.

A reported idle program can serve as an application-defined readiness contract. The engine does not equate idle state, completed task counts or native modes with verified input readiness.

## Remote evidence

Native peers negotiate the optional `semantic_snapshot` operation. `Request::Semantic` returns `Response::Semantic` with:

- The host session identity and current `TerminalIntelligence`.
- The selected host `active_command_id`, when observed.
- Bounded host command identities, prompt links, parent links and explicit start/completion evidence.

This operation requires history permission, including for unscoped peers. It does not expose retained semantic metadata to visible-only grants. Legacy peers fail capability preflight before the request is sent. Existing synchronization messages and permissions remain unchanged.

Use the authenticated host response as a separate observation. Do not substitute a replica's replay metadata for host process evidence. Validate the session identity before associating the response with a terminal. Host command IDs do not identify replica-local commands.

Native peers can also negotiate `semantic_subscription`. Call `Client::subscribe_semantic(None)` after attachment, then await `next()` for incremental host evidence. The first response includes current host evidence and starts at its semantic cursor. No polling timer runs while the session is idle.

To resume retained evidence, supply the last `SemanticCursor`. Each response contains at most `MAX_SEMANTIC_ENTRIES` observations and 4 MiB of encoded timeline data. The recovery snapshot has a separate bound from the host state. Continue calling `next()` to drain remaining pages. Slow readers do not grow a per-client event queue.

For standalone hosting, use `Host::with_semantic_history(launches, capacity)` to enable capture before processes produce output. Embedded owners call `Session::set_semantic_timeline_capacity` before sharing. Subscriptions never enable capture or increase retention. Disabled, cleared, evicted or oversized observations produce an explicit `timeline.gap`. A gap response includes a current host snapshot; it cannot recover the missing transitions. Snapshot evidence is current, not a replay baseline for retained events.

Both semantic operations require history permission. Revoking or changing a grant closes existing connections and pending subscriptions. Switching attachments invalidates an outstanding watch. Dropping a pending `next()` cancels its separate stream without releasing writer authority. A subscription retains its cursor only after a validated response, so cancelled reads can resume.

Published application sessions also use separate semantic streams through the device daemon. Both the remote grant and the publisher grant must allow history. Cancelling a semantic read does not block the publisher's ordered command stream.

Semantic cursors include session identity and capture state. They are not output, frame or signal cursors. Legacy peers reject subscription preflight before sending the request. Existing synchronization messages remain unchanged.

No network connection is needed to inspect or produce local semantic evidence.

## Other protocol surfaces

The native terminal already handles clipboard exchanges, cell hyperlinks and terminal query replies. These surfaces have different owners from lifecycle evidence.

- Clipboard callbacks expose local request status and MIME counts. Clipboard content does not belong in semantic history. Any remote clipboard extension needs a separate host permission.
- Hyperlinks remain untrusted cell metadata. `LinkIntent` requires explicit host activation; a link is not a command relationship or remote identity.
- ENQ and XTVERSION replies identify the configured terminal implementation. They do not establish a child's identity, readiness or work result.

Possible extensions include metadata-only clipboard audit events and additional documented OSC 633 properties. Each extension needs bounded retention, explicit source information and privacy review. Keep unknown properties unknown; do not infer their meaning from screen text.

## Embedder trust boundaries

Terminal output can contain hostile escape sequences and sensitive data.
Framing checks, text limits and display filtering do not authenticate the child.
Keep child reports separate from host grants and verified process evidence.
Do not execute commands, approve requests or change permissions from a reported status.

Normalized intelligence display text removes controls and invisible formatting.
Raw terminal events, recording bytes, paths and hyperlink URIs are not safe display strings.
Escape them for the destination UI, log format or markup language.
Do not feed exported text directly into another live terminal.

### Clipboard and hyperlinks

Clipboard reads and writes default to denied.
Each direction needs its own `SessionOptions` grant and a host `ClipboardProvider`.
These are session-wide grants, not proof of a requesting program's identity.
An allowed clipboard read can disclose clipboard contents to any child that can write terminal output.
Keep grants narrow and disable them for untrusted sessions.
Providers must validate MIME data and apply their own size, format and platform rules.
An empty write clears the clipboard; it is not an absent request.
Clipboard event records contain status and counts, not clipboard contents.
Raw recordings can still contain clipboard escape payloads or echoed clipboard data.

`LinkIntent` contains an untrusted destination, even after explicit activation.
The engine does not open the URI or authorize a launcher.
Parse the URI and allow only schemes required by the host application.
Reject controls and ambiguous destinations before display or launch.
Treat file paths, custom schemes and executable handlers as separate permissions.
Do not use a shell to open links.
Show the actual destination before a sensitive external action.

### Retention, export and replay

Titles, directories, agent IDs, context metadata and task labels can expose private information.
Signal journals and semantic timelines can retain earlier values after the current value changes.
Limit retention and access before enabling capture.
Disabling capture does not erase copies already read, logged or exported.

Interchange disclosure controls whole categories, not individual secrets.
Raw recording output includes OSC reports, clipboard payloads and in-band images.
Native snapshots can contain hidden screens, scrollback and parser state.
Input redaction cannot remove input echoed into output.
Metadata redaction does not remove metadata embedded in an allowed recording or semantic timeline.
Review each allowed category before export.

Interchange integrity checks detect corruption, not a trusted sender.
Portable replay keeps recorded input inert and disables host file, temporary-file and shared-memory image access.
`trust_native_snapshot` authorizes native decoding only; it does not restore those resource grants.
Native snapshot decoding remains unsuitable for untrusted sources.
Apply explicit byte, dimension, image and duration limits to imported data.

### Operations grants

`terminal_engine_operations::Permissions` grants runtime operations, not caller identity or session isolation.
Read-only operations can still disclose visible text and intelligence.
The host must authenticate callers and restrict which sessions each service can reach.
Schema validation, contract fingerprints and MCP annotations do not grant authority.
Document capture also requires explicit consent; workflow input requires both workflow and send permission.
An `interact` grant permits its input actions without a separate send grant.
Drop or cancel pending work when its host authority ends.
Cancellation cannot retract input already submitted to a transport.

