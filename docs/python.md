# Python sessions and clients

Use this path to embed the engine in Python through UniFFI.
Generate bindings and their native library from the same source revision.
A wheel built locally describes its build host, not every compatible operating system.

## Start with a local session

Generate the module from a source checkout:

```sh
bash crates/bindings/generate-bindings.sh python
```

The default output directory is `target/bindings/python`.
Keep its generated module and shared library together on `PYTHONPATH`.
Use the [Python proof](../crates/bindings/python/proof.py) as a complete PTY example.
Its basic session lifecycle is:

```python
import terminal_engine_bindings as te

session = te.Session.spawn("/bin/sh", ["-c", "printf 'ready\n'"], 80, 24, None)
try:
    observation = session.wait_text("ready", 3000).result()
    print(observation.text)
finally:
    session.shutdown()
```

The text wait observes content. It does not prove process exit or final drainage.
Use `wait_exit(timeout_ms).result()` for process exit and drained output.
Keep the final observation before calling `shutdown()`.
For a distributable wheel, follow the [distribution guide](distribution.md#python-wheels).

## Waits, input, and errors

`Session` embeds a local session through UniFFI.
Its methods are blocking foreign calls, not Python coroutines.
`wait`, `wait_text`, `wait_exit`, and `interact` return a `WaitOperation`.
Call `result()` once to obtain an `Observation`.
Only one wait or interaction can be pending per session.
A second operation raises `te.BindingError.Busy`.

Local failures raise `te.BindingError` variants.
For example, `result()` raises `te.BindingError.TimedOut`, `Cancelled`, or `Closed`.
It does not return a result with a `failure` field.
`BindingError.Engine` carries an error `category` and diagnostic `message`.
Match the category rather than parsing that message.

`send(bytes, guard)` and `key(event, guard)` return an admission receipt.
Pass `None` when no revision guard is needed.
`input_delivery(receipt)` reports OS delivery, not child processing.
`interact` sends once, then waits for fresh evidence.
If its wait fails, inspect `operation.input_receipts()` before deciding what to do.
A timeout or cancellation does not retract admitted input.
Do not retry admitted bytes because observation failed.

Use `operation.cancel()` to wake a pending wait without closing the session.
Dropping the operation also requests cancellation.
Call `shutdown()` explicitly to close the terminal and join its owner.
Shutdown releases pending waits with `BindingError.Closed`.
Later session, controller, and observer calls fail.

## Observations and semantic evidence

Observations expose typed `intelligence`, frame `revision`, `output_revision`, and `signal_revision`.
These revisions have different meanings.
Use `Condition.from_json()` with the native [condition format](automation.md).

Current intelligence includes `application` terminal modes, scoped progress, and explicit agent status.
`progress.context_id` identifies the reported execution scope; `None` means the root.
`agent.status_revision` changes on an explicit status report, not an unrelated metadata patch.
Restoring an ancestor's report does not make that report fresh.
For example:

```python
condition = te.Condition.from_json(
    '{"signal_state":{"agent_status":{"code_agent":"codex","status":"awaiting-input"}}}'
)
operation = session.interact(b"continue\r", condition, 3000, None)
try:
    observation = operation.result()
except te.BindingError.TimedOut:
    admitted = operation.input_receipts()
    # Retain these receipts. Do not resend admitted input.
```

Agent status, execution contexts, and terminal modes do not prove identity or grant permission.
`command_history()` returns bounded metadata without command text.
`CommandInfo.parent_id` links commands in explicitly reported nested shells.
`CommandEnd.CONTEXT_EXIT` closes an unfinished command without proving completion or an exit code.
Only `CommandEnd.COMMAND_END` reports command completion.

Use `diagnostics_json()` for content-free state.
To retain local semantic history, first call `set_semantic_timeline_capacity(n)`.
Then read `semantic_timeline_json(after_revision)` and check its `gap` field.
Capacity zero clears and disables capture; enabling capture does not backfill history.
The timeline can contain sensitive child reports. Do not log it as diagnostics.

## Controllers, documents, and remote clients

Use `interactive_controller()` for local interactive input and `observer_view()` for an independent read-only view.
A controller needs `set_input_owned(True)` and `focus(True)` before input.
Handle its returned `effect`, including ignored input, clipboard requests, paste review, and link requests.
The binding does not perform those host side effects.
Honor `next_deadline_ms` with one host timer; do not poll.
An observer cannot acquire input ownership.
Direct `Session.send` remains a standalone host API, separate from controller ownership.

Call `start_document()` to capture future command history.
Document capture is opt-in and does not backfill earlier output.
Search matches use half-open UTF-8 byte offsets, not Python character indexes.
Pause capture before private output. A pause also disables snapshots for that document.
`stop_document()` retains captured data; `clear_document()` drops it.

Generate with `--remote` for `RemoteClient`, `--device` for `DeviceClient`, or `--directory` for device directory lookup.
These clients raise `te.RemoteError`, not `te.BindingError`.
For uncertain remote input, retain its UUID and query `receipt`; do not replay input automatically.
`RemoteClient.watch()` watches terminal replica updates, not the host semantic subscription.
Use `semantic_snapshot()` or `subscribe_semantic(since)` for [host evidence](client-interfaces.md#generated-python).
For bindings after 0.7.0, replace subscription `close()` with `cancel()`.
Replace `DeviceClient.close()` and `DeviceTarget.close()` with `shutdown()`.
For `BindingError` and `RemoteError` variants with a `message` field, read `detail` instead.
This keeps the native error text separate from Kotlin's `Throwable.message`.
With `--device`, `DeviceClient.target()` binds calls to one host and session.
Use that target for all lease operations.
For remote exports, retain the `ArtifactManifest` and verify chunks with `artifact_range`.
An export still requires host history permission.

## Generated clients and language proofs

Generate a language module with `bash crates/bindings/generate-bindings.sh python`
from a source checkout. Substitute `swift` or `kotlin` for other languages.
Run `bash crates/bindings/run-language-proof.sh swift` with `swiftc` installed.
The `kotlin` proof requires `kotlinc`, Java and `JNA_JAR` pointing to JNA.
Use `shutdown()` for terminal shutdown. Kotlin's `close()` releases the binding object.

Run `bash crates/bindings/run-python-proof.sh` to generate the module and run both
the real PTY example and [Python contracts](../crates/bindings/python/contracts.py).
The contracts cover keyboard admission, privacy, documents, controllers, observers, and scoped semantic evidence.
Output callbacks run on the owner thread and can contain sensitive data.
Do not block or call back into the session from a callback.
Such re-entry raises `BindingError.ReentrantCall`.

## Updating generated clients

Regenerate every language module after changing the native library or selected features.
UniFFI checks interface signatures, but it does not make mismatched record layouts compatible.
Never mix generated code from published `0.3.0` with this checkout's library.

Added record fields have binding constructor defaults:
`CommandInfo.parent_id`, `ProgressSignal.context_id`, and `TerminalIntelligence.application` default to `None`.
`AgentMetadata.status_revision` defaults to zero when a caller constructs a record.
New fields follow the existing fields, preserving old Kotlin positional arguments.
These defaults preserve source-level construction, not the old native ABI.
See the [migration notes](compatibility.md#changes-after-published-030) for Rust changes.

## Related guidance

See [diagnostics and errors](diagnostics.md), [compatibility and stability](compatibility.md), and the [capability index](../README.md).
