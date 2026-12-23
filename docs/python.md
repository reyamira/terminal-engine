# Python sessions and clients

Use Python to embed local terminal sessions or connect to an approved remote host.
Distributed wheels support Python 3.10 or later on Linux x86_64 with glibc.
They include the full local, remote, device, and directory APIs.
Python has no runtime package dependencies.
The wheel includes a generated ctypes module and its matching [native C library](client-interfaces.md#native-c-sdk).
Installing a wheel does not require Rust, Zig, a C compiler, or Python build tools.

## Install an independent package

Use the tested wheel and its `.whl.sha256` file from the [distribution bundle](distribution.md#python-wheels).
Keep both files in one directory and verify the checksum before installation.
The checksum detects changed bytes; use the distribution's provenance to authenticate the source.
Version 1.6.0 distributions remain previews.
The embedded `_build.json` reports `distribution_status` for each wheel.
Version 1.7.0 starts the documented stable native C ABI contract on Linux x86_64 with glibc.
This status describes the native SDK distribution, not a new stability guarantee for Python source APIs.

```sh
cd /path/to/tested-wheels
sha256sum --check terminal_engine_bindings-*.whl.sha256
python3 -m venv /tmp/terminal-engine-app
/tmp/terminal-engine-app/bin/python -m pip install --no-index --no-deps \
  --only-binary=:all: terminal_engine_bindings-*+directory-py3-none-linux_x86_64.whl
cd /tmp
/tmp/terminal-engine-app/bin/terminal-engine-example features
/tmp/terminal-engine-app/bin/terminal-engine-example local
/tmp/terminal-engine-app/bin/terminal-engine-example run /usr/bin/printf 'hello\n'
```

The `features` command reports the compiled features and minimum glibc version.
All APIs are present; remote access still requires an approved host and its connection credentials.
No display server or GPU is required.

`run` executes a literal program with separate arguments.
It prints the final terminal screen and returns the child's exit code.
Its default deadline is 30 seconds.
Use `run --timeout-ms 5000 PROGRAM ARGUMENT...` to select another deadline.
It does not forward host keyboard input or provide a graphical terminal.
For interactive applications, use `Session` input and observation methods directly.

For example, this starts a real Vim session without user configuration:

```python
import terminal_engine_bindings as te

session = te.Session.spawn(
    "vim", ["-Nu", "NONE", "-n", "-i", "NONE", "-c", "echo 'vim-ready'"],
    80, 24, None,
)
try:
    session.wait_text("vim-ready", 3000).result()
    session.resize(100, 30)
    session.send(b":q!\r", None)
    final = session.wait_exit(3000).result()
    assert final.exit_code == 0 and final.output_drained
finally:
    session.shutdown()
```

### Versions, features, and upgrades

Wheel versions include `+local`, `+remote`, `+device`, or `+directory`.
Wheel metadata uses PEP 440 versions; `engine_version` keeps the exact engine SemVer.
For engine `1.0.0-rc.1`, the local wheel version is `1.0.0rc1+local`.
Other variants use `1.0.0rc1+remote`, `1.0.0rc1+device`, or `1.0.0rc1+directory`.
Use the normalized version in wheel filenames and `pip` version requirements.
Native runtime checks compare the raw engine version, not the wheel version.
Each variant includes local PTYs.
Remote adds authenticated host connections; device and directory add their corresponding client APIs.
Select a variant when building with `--remote`, `--device`, or `--directory`.
Use a separate `--out-dir` for each variant.
Variants replace each other; Python extras cannot enable native features.

To upgrade, install the complete new wheel with `pip install --upgrade --force-reinstall --no-deps PATH_TO_WHEEL`.
Use the same options when replacing one feature variant with another.
Restart Python processes after replacement.
Do not replace only the shared library or generated module.
The builder rejects native versions or features that do not match the source and generated API.
On import, packaged clients check the native digest, operating system, architecture, minimum glibc, compiled version, and feature set.
The generated module requires the shared C ABI and its SDK extension.
These checks detect accidental mismatches; they do not authenticate an untrusted wheel.
`native_build_info()` returns the compiled engine version and feature list as JSON.

### Platform boundaries

Distributed wheels support Linux x86_64 with glibc only.
The `linux_x86_64` tag identifies the native operating system and architecture.
It does not certify manylinux, musllinux, or compatibility with every Linux distribution.
The wheel records its required glibc version in `_build.json` and rejects an older or different libc.
Linked system libraries must also satisfy the built library's requirements.
macOS, ARM64, musl, 32-bit hosts, cross-target libraries, and Windows wheels are outside this distribution contract.
The wheel uses ctypes, so its native code does not depend on a CPython minor-version ABI.
Review the wheel's redistribution notices before distributing it.
The source builder also supports host-native verification wheels for existing platform checks.
Those checks do not extend the distributed binary support contract.

### Build from a tested native SDK

Wheel producers need Python 3.11+, `venv` with `ensurepip`, and the following packaging tools.
Consumers need only Python and pip.
Use a verified, extracted full-directory SDK from the same source revision.
The builder checks its `SHA256SUMS`, native identity, schema, and library digest.
It copies the SDK library and notices without rebuilding the native code.

```sh
python3 -m venv target/python-tools
target/python-tools/bin/python -m pip install packaging build 'setuptools>=77' 'wheel>=0.45'
PYTHON="$PWD/target/python-tools/bin/python" \
  bash crates/bindings/package-python.sh --directory \
  --library /path/to/tested-sdk/lib/libterminal_engine_interop.so.1 \
  --out-dir /tmp/python-directory
```

The wheel and its checksum appear in `/tmp/python-directory/wheels`.
Use an empty output directory.
The package includes `_schema.json` and its digest alongside the native library and build record.
The script installs the wheel offline outside the checkout, without Python build tools.
It checks the complete installed API, real local PTYs, terminal contracts, and shared conformance vectors.
If Vim is installed, it also starts Vim, resizes its terminal, and exits through terminal input.
No package is published.

### Verify optional native clients

For a full independent remote and device proof, build matching fixture executables.
Building these fixtures requires the native prerequisites in [development](development.md).
Pass the tested SDK library to avoid rebuilding the wheel's native code:

```sh
export CARGO_TARGET_DIR="$PWD/target/graphics"
cargo build --release --locked --manifest-path crates/c/Cargo.toml \
  -p terminal-engine-bindings -p terminal-engine-remote \
  --features directory --example remote_python --bin terminal-engine-device
PYTHON="$PWD/target/python-tools/bin/python" \
  bash crates/bindings/package-python.sh --directory \
  --out-dir target/python-directory \
  --library /path/to/tested-sdk/lib/libterminal_engine_interop.so.1 \
  --remote-proof "$PWD/target/graphics/release/examples/remote_python" \
  --device-proof "$PWD/target/graphics/release/terminal-engine-device"
```

These commands use the default `CARGO_TARGET_DIR` of `target/graphics`.
If you set another target directory, use its fixture path.
The fixture creates private host credentials and runs a real terminal on the same machine.
It does not use an external network peer or relay.
The installed wheel exercises authenticated input, observations, semantic subscriptions, cancellation, and permission checks.
Its feature manifest must contain `local`, `remote`, `device`, and `directory`, in that order.
The seven-client SDK gate requires both fixtures.
It retains the exact installed wheel and checksum for distribution.
It also replays the unchanged generated Python client against the compatible replacement SDK.
The wheel itself rejects a library-only replacement; upgrade the complete wheel instead.

## Start with a local session

Generate the module from a source checkout:

```sh
bash crates/bindings/generate-bindings.sh python
```

The default output directory is `target/bindings/python`.
Keep its generated module and shared library together on `PYTHONPATH`.
Generation copies the native library into that output directory.
Later builds for another feature variant do not replace that copy.
If you already have a [native SDK archive](client-interfaces.md#generate-clients-from-the-same-library), use `--library FILE` with its extracted shared library.
The generator reads the enabled features from that library.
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

## Local host policies

`SpawnOptions` accepts independent `terminal`, `retention`, and `owner` records.
Each omitted record keeps the current defaults.
`pending_operation_limit` sets one shared bound for waits and interactions.
The default is one; zero is invalid.
Mailbox capacity and requests per turn must also be positive.
An owner time budget of zero still permits one request per turn.

For example:

```python
options = te.SpawnOptions(
    program="/bin/cat", arguments=[], columns=80, rows=24,
    working_directory=None, environment={}, inherit_environment=True,
    terminal=te.TerminalSettings(
        semantic_capture=te.SemanticCapture.DISABLED,
        reply_policy=te.ReplyPolicy.HOST_MANAGED,
        title_report_enabled=False,
        clipboard_write_max_bytes=1024 * 1024,
        image_storage_limit=16 * 1024 * 1024,
    ),
    retention=te.RetentionSettings(command_capacity=64, timeline_capacity=8192),
    owner=te.OwnerSettings(mailbox_capacity=128, requests_per_turn=32),
    pending_operation_limit=4,
)
session = te.Session.spawn_with_options(options, None)
try:
    effective = session.effective_configuration()
    print(effective.pending_operation_limit)
finally:
    session.shutdown()
```

`effective_configuration()` reports applied terminal settings, current retention capacities, owner scheduling, and pending-operation admission.
It does not report terminal content.
Timeline capacity changes also appear in this report.

`TerminalSettings` defaults to metadata capture, native replies, enabled title reports, and denied clipboard access.
The default clipboard write transaction limit is 64 MiB.
A larger limit does not grant clipboard access.
Full semantic capture requires both `semantic_capture=te.SemanticCapture.FULL` and `full_capture_consent=True`.
Full capture can retain sensitive command and error payloads.

`image_storage_limit` limits decoded image bytes per screen; zero disables images.
Its default, `None`, preserves the native default budget.
The effective report contains the applied native image budget.
Image file, temporary-file, and shared-memory access remain denied unless the host enables their separate `image_*_access` fields.
A larger image budget does not enable these grants.

With `te.ReplyPolicy.HOST_MANAGED`, the host handles terminal requests from output and submits replies with `submit_host_reply(bytes)`.
Native replies remain disabled.
Other reply policies reject this method.
Child requests never grant host permissions.

Retention defaults are 256 commands, 256 prompts, 256 signals, and no timeline.
Zero disables retained entries; active command evidence can temporarily exceed its capacity.
Larger capacities do not enable full capture or restore discarded history.
Owner defaults are 256 mailbox requests, 64 requests per turn, and a two-millisecond request budget.
The time budget is checked between requests, not during a request.

## Waits, input, and errors

`Session` embeds a local session through the shared C ABI.
Its methods are blocking foreign calls, not Python coroutines.
`wait`, `wait_text`, `wait_exit`, and `interact` return a `WaitOperation`.
Call `result()` once to obtain an `Observation`.
By default, only one wait or interaction can be pending per session.
At the configured `pending_operation_limit`, another operation raises `te.BindingError.Busy` before admitting its input.
Pending operations have independent deadlines, cancellation, results, and input receipts.
The host must coordinate concurrent input producers.

Local failures raise `te.BindingError` variants.
For example, `result()` raises `te.BindingError.TimedOut`, `Cancelled`, or `Closed`.
It does not return a result with a `failure` field.
`BindingError.Engine` carries an error `category` and diagnostic `detail`.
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
Compiled features do not grant host permissions, device application approval or writer ownership.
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
Install generated code and its native library together.
Do not reuse an older UniFFI library with these clients. The direct C ABI version alone does not describe the generated records.
Do not mix generated modules or libraries from different releases.

Added record fields have binding constructor defaults:
`CommandInfo.parent_id`, `ProgressSignal.context_id`, and `TerminalIntelligence.application` default to `None`.
`AgentMetadata.status_revision` defaults to zero when a caller constructs a record.
New fields follow the existing fields, preserving old Kotlin positional arguments.
These defaults preserve source-level construction, not the old native ABI.
See the [upgrade notes](compatibility.md#upgrade-notes) for Rust changes.

## Related guidance

See [diagnostics and errors](diagnostics.md), [compatibility and stability](compatibility.md), and the [capability index](../README.md).
