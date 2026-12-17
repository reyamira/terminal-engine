# Python sessions and clients

Use this path to embed the engine in Python through UniFFI.
Generate bindings and their native library from the same source revision.
A wheel built locally describes its build host, not every compatible operating system.

## Start with a local session

Generate the module from a source checkout:

```sh
bash crates/bindings/generate-bindings.sh python
```

Keep the generated module and shared library together on `PYTHONPATH`.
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
For a distributable wheel, follow the [distribution guide](distribution.md#python-wheels).

## Observations, input, and diagnostics

`terminal-engine-bindings` embeds a session in a Python process through UniFFI.
Use `diagnostics_json()` for content-free state. To opt into local semantic
history, call `set_semantic_timeline_capacity(n)` before reading
`semantic_timeline_json(after_revision)`. Do not log that history as diagnostics.
For remote exports, retain the `ArtifactManifest` and verify chunks with
`artifact_range`. An export still requires host history permission.
Use `Condition.from_json()` with the same condition format. Python observations
expose typed `intelligence` and revision fields. `send` returns an admission
receipt. Check the result's `failure` field after an interaction, even if
the call returned normally.
Use `interactive_controller()` for local input, `observer_view()` for a
separate read-only view and `start_document()` for opt-in command history.
With `--device`, `DeviceClient.target()` binds calls to one host and session.
Use that target for all lease operations. For local wheel installation, see
[distribution](distribution.md).

## Generated clients and language proofs

Generate a language module with `bash crates/bindings/generate-bindings.sh python`
from a source checkout. Substitute `swift` or `kotlin` for other languages.
Run `bash crates/bindings/run-language-proof.sh swift` with `swiftc` installed.
The `kotlin` proof requires `kotlinc`, Java and `JNA_JAR` pointing to JNA.
Use `shutdown()` for terminal shutdown. Kotlin's `close()` releases the binding object.

Run `bash crates/bindings/run-python-proof.sh` to generate the module and run
the real PTY example in `crates/bindings/python/proof.py`. Call `shutdown()`
explicitly to close a session. Only one wait can be pending per session.
Output callbacks run on the owner thread and may contain sensitive data. Do not block or call back
into the session from a callback.

## Related guidance

See [diagnostics and errors](diagnostics.md), [compatibility and stability](compatibility.md), and the [capability index](../README.md).
