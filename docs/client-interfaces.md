# Client interfaces

## Generated Python

Generate Python from the built UniFFI library with `crates/bindings/generate-bindings.sh --remote python`.
The generated API uses native typed records for terminal intelligence, semantic events, commands, and document pages.
Child reports remain untrusted data.

`RemoteClient.semantic_snapshot()` returns current host evidence and a snapshot.
`RemoteClient.subscribe_semantic(since)` creates an independent cursor without a background reader.
Call `next(timeout_ms)` for one bounded page.
A timeout or failed read does not advance the cursor.
Persist `cursor()` to resume later.
Call `close()` to cancel pending subscription reads without closing the remote client.

The remote host must grant history access and negotiate semantic subscriptions.
A local terminal replica does not provide host semantic evidence.
Check `timeline.gap` before using transitions.
A gap does not prove what happened during missing observations.

Approved device applications can use `DeviceTarget.semantic_snapshot()` and `semantic_watch(cursor, timeout_ms)`.
Keep the previous cursor after a failed read.
Target closure cancels its pending reads.

## Local structured documents

Capture remains opt-in through `start_document`.
`document_page(query, cursor, limit)` returns typed commands, output availability, references, and retention gaps.
Pages exclude native screens.
The native cursor binds its document and query and excludes later appends.
Keep the query unchanged when using `next_cursor`.
Page limits are 1–256 commands and 8 MiB of output.

`export_document(query, output, screens, max_bytes)` applies independent disclosure choices and a serialization byte limit.
Set both disclosure choices to false for metadata-only export.
Output and screens can contain secrets.
A byte-limit error returns no partial export.
The older `document_json()` API still exports all retained native data and remains sensitive.

## Typed operations and TypeScript

Local `document_history`, `document_search`, `document_page`, and `document_export` have typed result schemas.
The operation host must grant `document` permission for every document call.
Operation exports omit screens and omit output unless `output: true`.
Remote `semantic_snapshot` and `semantic_watch` have typed host-evidence result schemas and require history permission.
All remote response payloads retain the shared protocol envelope.

Generate surface-specific TypeScript with the operation CLI's `typescript` command.
Use `remote typescript` for the remote adapter.
Verify the server manifest with `verifyTerminalContract` before sending calls.
Use `terminalCall` for pinned CLI or socket requests and `terminalMcpCall` for MCP requests.
`TerminalResponse<T>` describes JSON-line success and failure envelopes.
`terminalUnwrap<T>` returns the typed payload or throws an error with its native code.
These types do not validate transport responses at runtime.
Use a lossless JSON codec for `number | bigint`; ordinary JSON parsing can lose integer precision.

### Workflows

`workflow` uses the existing host scheduler on CLI, socket, MCP, and Rust surfaces.
Generated TypeScript includes native workflow steps, conditions, and structured results.
Use explicit session UUIDs in every step; workflows do not accept `latest`.
The host must grant `workflow` permission.
If any step sends input, the host must also grant `send` permission.
Socket workflows must target the connection's attached session.
Input steps also require that connection's input lease.

Set `timeout_ms` from 1 through 86,400,000 milliseconds.
The default total deadline is 30 seconds.
Native validation bounds the dependency graph, conditions, input, concurrency, and work per poll.
Workflows allow at most 1,024 steps and 1 MiB of total input.
Each condition allows 1,024 nodes and depth 32.
Each input action must fit the per-poll byte budget.
The host rejects invalid workflows before executing any step.
Use `max_concurrency`, `max_steps_per_poll`, and `max_input_bytes_per_poll` to reduce work budgets.
`max_output_bytes` limits the combined UTF-8 text retained by workflow observations.
The default is 4 MiB, and the maximum is 16 MiB. This does not increase transport frame limits.
An observation that exceeds the remaining budget fails instead of returning partial text.
Use `input_from` to send with a guard from a preceding wait, subscription, or capture.
Its `step` field names the observation source and creates an implicit dependency.

Disconnect and request cancellation stop future workflow input without terminating sessions.
Cancellation cannot retract submitted input.
An accepted workflow returns per-step status, results, and diagnostics, including timeout or cancellation.
Input receipts prove admission, not child execution.
Keep all receipts when deciding whether to retry.

## Focused real-client checks

Run `crates/bindings/run-language-proof.sh python --remote` for local PTY and document contracts.
After generation, set `PYTHONPATH` to the generated Python directory.
Run `cargo run --release -p terminal-engine-bindings --features remote --example remote_python` for direct remote semantic contracts.
The proof starts a private local host and does not use public discovery or relays.
Run `crates/operations/run-typescript-proof.sh target/graphics/release/terminal-engine-operations` after building operations with `remote`.
This check compiles CLI, socket, MCP, and remote bindings and runs a real local PTY client.
