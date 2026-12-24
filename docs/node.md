# Node.js integration

Use `@terminal-engine/node` for JavaScript and TypeScript clients of the shared [C SDK](client-interfaces.md#native-c-sdk).
CommonJS and ESM use one generated runtime with included TypeScript declarations.
The full SDK profile includes local sessions, observers, documents, remote clients, approved device applications and directory lookup.
Node.js 18 or later is required. The bridge uses Node-API 8.
Native waits and shutdown joins run outside the JavaScript event loop.

This guide describes version 2.0.0, which replaces the 1.7.0 Node packages.
Published 1.7.0 archives retain their original APIs, package names and signed records.
For those archives, use the documentation from the matching release source.
For a 1.7.0 application, start with [migration guidance](#migrate-existing-node-applications).

## Build and install

The package has two deliveries of the same runtime:

- The seven-SDK export contains one self-contained Linux x86-64 glibc tarball.
- Multi-platform npm installation uses the JavaScript package and one matching optional native package.

The installed application needs no Rust, Zig, C++ compiler or source checkout.
Native packages include the bridge, C library, schema, build metadata and redistribution notices.
Keep the packaged native files together.
Self-contained packaging includes the engine and bridge, not every system library.
Linux bridges built with the host compiler use the system `libstdc++.so.6`.
Check `PLATFORM.json` field `bridge.minimumGlibcxx` for the required GLIBCXX version.
The producer rejects requirements above `GLIBCXX_3.4.32`; a package can have a lower recorded minimum.
Zig-built bridges, including builds with `TERMINAL_ENGINE_GLIBC`, include their C++ runtime.
Packages built with GCC on Alpine need the `libstdc++` and `libgcc` packages at run time.

For a Linux x86-64 glibc source build, configure the [native build inputs](development.md).
The producer needs Rust, Zig, Python, Node headers, a C++17 compiler, npm and cached build dependencies.
Run these commands from the checkout:

```sh
archive=$(bash crates/c/package.sh --directory)
sdk=$(mktemp -d)
tar -xzf "$archive" --strip-components=1 -C "$sdk"
out=$(mktemp -d)
js=$(bash crates/bindings/typescript/package.sh "$sdk" "$out")
app=$(mktemp -d)
cd "$app"
printf '{"private":true}\n' > package.json
npm install --offline --ignore-scripts --omit=optional --no-audit --no-fund "$js"
./node_modules/.bin/terminal-engine-node local
./node_modules/.bin/terminal-engine-node run /usr/bin/printf 'hello\n'
```

`package.sh` requires an SDK prefix and an empty output directory outside the checkout.
It prints the self-contained archive path and writes both deliveries under `out/bundled` and `out/npm`.
The bundled archive is named `terminal-engine-node-VERSION-x86_64-unknown-linux-gnu.tgz`.
It includes its Linux native payload; runtime SDK path settings are not required.
Use `--bundle` before the SDK prefix to build only this archive and write it directly to the output directory.
For a build without network access or an npm cache, set `TE_NODE_DEPENDENCIES` to a directory with the npm archives of the build dependencies.
These commands build local packages. They do not publish packages.

For a multi-platform registry installation, pin the JavaScript package version and keep optional dependencies enabled.
For offline npm-layout installation, explicitly install the JavaScript tarball and the host's native tarball from `out/npm`.
Use the native package for the application host, not the build host.
The optional dependency version must match the JavaScript package exactly.
See [platform boundaries](#platform-and-verification-boundaries) before distributing another target.

The packaged `local` example exchanges input with a real shell.
The `run` command executes a literal program with separate arguments.
It prints the final terminal screen and returns the child's exit code.
It has a 30-second deadline and performs shutdown and disposal on every path.
It does not forward host keyboard input or provide a graphical terminal.

## Embed a real application

Save this as `vim.cjs` in the installed application directory:

```javascript
const te = require('@terminal-engine/node');

async function main() {
  const session = await te.Session.spawn_with_options(new te.SpawnOptions({
    program: 'vim',
    arguments: ['-Nu', 'NONE', '-n', '-i', 'NONE', '-c', "echo 'vim-ready'"],
    columns: 80,
    rows: 24,
    working_directory: null,
    environment: {},
    inherit_environment: true,
  }), null);
  try {
    const ready = await session.wait_text('vim-ready', 3000);
    try { await ready.result(); } finally { await ready.dispose(); }
    await session.resize(100, 30);
    const receipt = await session.send(Buffer.from(':q!\r'), null);
    try {
      console.log('Admitted bytes:', await receipt.end() - await receipt.start());
    } finally {
      await receipt.dispose();
    }
    const exit = await session.wait_exit(3000);
    try {
      const final = await exit.result();
      if (final.exit_code !== 0 || !final.output_drained) throw new Error('Vim failed');
      console.log('Vim exited with drained output');
    } finally {
      await exit.dispose();
    }
  } finally {
    try { await session.shutdown(); } finally { await session.dispose(); }
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
```

Run it with `node vim.cjs` after installing Vim.
For ESM, use `import * as te from '@terminal-engine/node'`.
TypeScript uses the included declarations without a separate types package.
Generated methods and fields follow the schema's snake-case names.
Records use constructors such as `new SpawnOptions({...})`.
Enums use exported variants such as `SemanticCapture.Metadata` and `ReplyPolicy.HostManaged`.

## Ownership, waits and cancellation

`Session.spawn_with_options` starts a real PTY and one native session owner.
`Session.spawn(program, arguments, columns, rows, listener)` provides the simpler generated constructor.
Pass `null` as the listener when raw events are not needed.
Always shut down the session, then dispose its handle in `finally`.
Shutdown stops and joins the owner. Disposal releases a handle; it does not replace shutdown.
Do not depend on garbage collection for child cleanup.

Wait methods return owned `WaitOperation` objects, not observations.
Await `result()` once, then dispose the operation.
Dispose every returned native object, including receipts, views, controllers and handles nested in result records.
Plain observations and byte arrays need no native disposal.
Await dependent calls; concurrent calls can finish in another order.

The default permits one pending wait per session.
Set `SpawnOptions.pending_operation_limit` to a larger finite `bigint` capacity when needed.
Use `waitResult` to connect an `AbortSignal` to native cancellation:

```javascript
const controller = new AbortController();
const operation = await session.wait_text('ready', 3000);
try {
  const observation = await te.waitResult(operation, { signal: controller.signal });
  console.log(observation.text);
} finally {
  await operation.dispose();
}
```

Call `controller.abort()` when the application cancels its request.
`waitResult` calls the operation's native `cancel()` and removes its abort listener after completion.
It handles an already-aborted signal. It never disposes the operation.
Do not cancel by abandoning a pending promise.
Cancellation does not close the session or retract input.
If completion wins the race, the completed result stands.

`wait_exit` includes final output ingestion and PTY EOF.
`wait_text` alone does not prove process exit or final output drainage.
`send(bytes, guard)` returns an owned `InputReceipt`, not proof of child processing.
Use `input_delivery(receipt)` to inspect operating-system delivery.
Do not resend admitted bytes because a later wait timed out.
Revision values and unsigned 64-bit counters are `bigint`; do not convert them to JavaScript `number`.
Match generated errors by class and `.tag`, such as `BindingError` with `Cancelled` or `TimedOut`.
Use diagnostic messages for people, not error classification.
`InternalError` reports bridge and compatibility failures; it does not establish that input failed.

Use explicit `finally` cleanup on Node 18.
Where `Symbol.asyncDispose` exists, async disposal also performs shutdown or cancellation before handle disposal.

## Bounded event capture

Raw event retention is opt-in. The default listener is `null`.
For bounded retention, pass `new te.EventCollector(outputLimit)` as the spawn listener.
`outputLimit` is a byte limit from 1 through 64 MiB. The collector retains at most 4,096 events.
Call `await collector.take()` to obtain events emitted before that call.
Each entry has a `bigint` `sequence` and an owned `event`.
An `Output` event's `bytes` can contain secrets and echoed input.

Collector overflow is permanent.
`take()` rejects with `EventOverflowError`, with code `TERMINAL_ENGINE_EVENT_OVERFLOW`, after data loss.
Draining the collector does not clear that error.
Session snapshots remain available through `observe()`.
A snapshot does not reconstruct missing raw output.

For direct listeners, implement `on_event(sequence, event)` and optionally `on_overflow(overflow)`.
The bridge queues at most 4,096 events or 8 MiB per session before reporting a gap.
Gap reports include the inclusive sequence range, event count and output byte count.
Without `on_overflow`, Node emits `TERMINAL_ENGINE_EVENT_OVERFLOW`.
Exit and drain events remain available.
Events own their data; do not block the JavaScript event loop inside a listener.
Listener exceptions produce process warnings, not native operation failures.

Events emitted before a native call returns reach JavaScript before that call's promise settles.
This also applies to shutdown, so final capture does not need a timer or event-loop delay.
Keep the listener alive until shutdown completes.

## Launch policies

Omit the optional `terminal`, `retention`, `owner` and `pending_operation_limit` fields to keep native defaults.
To override policies, use generated records:

```javascript
const options = new te.SpawnOptions({
  program: '/bin/sh', arguments: [], columns: 80, rows: 24,
  working_directory: null, environment: {}, inherit_environment: true,
  terminal: new te.TerminalSettings({
    semantic_capture: te.SemanticCapture.Metadata,
    reply_policy: te.ReplyPolicy.HostManaged,
    title_report_enabled: false,
  }),
  retention: new te.RetentionSettings({ command_capacity: 512n, timeline_capacity: 8192n }),
  owner: new te.OwnerSettings({ mailbox_capacity: 512n, requests_per_turn: 128n }),
  pending_operation_limit: 4n,
});
```

`effective_configuration()` reports effective terminal, retention, owner and pending-operation settings.
Owner defaults are 256 queued requests, 64 requests per turn and a 2-millisecond time budget.
The default pending-operation capacity is one.
Mailbox, requests-per-turn and pending-operation capacities must be positive.
The owner checks its time budget between indivisible requests.
Platform address limits still apply to capacities.

Semantic capture defaults to `SemanticCapture.Metadata`.
`SemanticCapture.Full` also requires `full_capture_consent: true` and can retain sensitive terminal content.
Reply policy defaults to `ReplyPolicy.Native`.
Only `ReplyPolicy.HostManaged` permits `submit_host_reply()`.
Validate child requests before submitting host replies.
Replies do not provide input receipts or prove child processing.

Title reports default to enabled.
`clipboard_read` and `clipboard_write` default to false.
`clipboard_write_max_bytes` defaults to 64 MiB; a byte budget does not grant clipboard access.
`image_storage_limit` is a `bigint` byte budget, or `null` for the native default.
Set it to `0n` to disable image commands.
`image_file_access`, `image_temp_file_access` and `image_shared_memory_access` each default to false.
These settings grant host resource access; an image budget does not enable them.
Temporary-file access permits validated reads and deletion. Shared-memory access permits reads and unlinking.

Commands, prompts and signals each retain 256 entries by default. Timeline retention defaults to zero.
Use `RetentionSettings` fields `command_capacity`, `prompt_capacity`, `signal_capacity` and `timeline_capacity`.
Zero disables retained entries, not live evidence.
These settings do not enable raw event capture or grant remote access.

## Versions and library replacement

Install the JavaScript package and any optional native package from the same release.
For an offline upgrade, replace the complete bundled tarball or both npm-layout tarballs.
Restart Node.js processes after replacement.
Do not copy only a `.node` file or only a C library into an older bundled installation.

The bundled loader validates package identity, engine version, features, target metadata, C ABI and expected schema.
A missing optional dependency reports the selected platform.
These checks detect accidental mismatches; they do not authenticate an untrusted package.
Review signed package provenance and notices before installation.

For an explicit compatible-library check, set `TERMINAL_ENGINE_LIBRARY` to the replacement library's absolute path.
Alternatively, set `TERMINAL_ENGINE_SDK_PREFIX` to a replacement SDK prefix.
The runtime requires ABI family 1, minor 2 or newer, required symbols and a compatible expected schema.
The replacement need not have the same engine version.
Keep its features sufficient for the saved client, and run preserved-client checks before deployment.
Only the supported stable native target has the [forward ABI guarantee](compatibility.md#forward-native-c-abi-contract).
Keep the original generated client and schema when testing an unchanged client.

## Platform and verification boundaries

| Native package | Rust target |
| --- | --- |
| `@terminal-engine/node-linux-x64-gnu` | `x86_64-unknown-linux-gnu` |
| `@terminal-engine/node-linux-arm64-gnu` | `aarch64-unknown-linux-gnu` |
| `@terminal-engine/node-linux-x64-musl` | `x86_64-unknown-linux-musl` |
| `@terminal-engine/node-linux-arm64-musl` | `aarch64-unknown-linux-musl` |
| `@terminal-engine/node-darwin-x64` | `x86_64-apple-darwin` |
| `@terminal-engine/node-darwin-arm64` | `aarch64-apple-darwin` |

For a target-specific source build, create a full SDK prefix first:

```sh
target=x86_64-unknown-linux-gnu
sdk=$(mktemp -d)
bash crates/c/build-target.sh "$target" "$sdk"
js=$(bash crates/bindings/typescript/package.sh "$sdk" "$(mktemp -d)")
```

Choose `target` from the table. The prefix determines the package target; `package.sh` has no target flag.
For an explicit GNU Linux baseline, set `TERMINAL_ENGINE_GLIBC=2.28` when building the prefix.
That path requires cargo-zigbuild and Zig for both Rust and C linking.
Foreign Linux builds use Zig cross-compilation by default.
macOS cross-builds require a configured Cargo linker and macOS SDK.
The producer records actual deployment metadata; it does not certify a release by compilation alone.

Each native tarball contains one target with `BUILD.json`, `PLATFORM.json` and notices.
Inspect both the bridge and C library's linked dependencies and runtime requirements.
The seven-SDK tarball targets Linux x86-64 glibc only.
Its C SDK build rejects glibc requirements above 2.39; inspect the effective requirement in the packaged metadata.
macOS load commands and deployment metadata do not prove execution on an older macOS release.
No package target implies Windows, browser, mobile, Electron-specific packaging or GPU-rendering support.

A cross-build establishes build evidence, not native execution.
Linux x86-64 glibc checks do not prove ARM64, musl or macOS execution.
Node 18 support needs installed-consumer execution on Node 18; Node-API version alone is not that evidence.
Do not expand a platform claim without its installed-package checks.

## Verify packaged consumers

After building the packages, run the focused consumer check from the checkout:

```sh
node crates/bindings/typescript/check-package.mjs "$out"
```

Pass the same output directory used by `package.sh`.
The check installs both the bundled archive and npm package pair outside the checkout.
It covers CJS, ESM, CLI, TypeScript, PTY contracts, cancellation, bounded events and shared conformance.
Add `--node /absolute/path/to/node` to select the consumer runtime, including Node 18.
The native SDK CI job selects Node.js 22; its result does not establish Node 18 execution.
Local Linux x86-64 glibc installed-consumer checks passed on Node 18.0.0, 18.20.8 and 26.15.1.
They covered both package deliveries, native lifecycle, remote and device APIs, and unchanged-client library replacement.
These local results do not establish execution on another native target.
The default compiler comes from `out/package/node_modules/.bin/tsc`; a global `tsc` is not required.
Use `--tsc /absolute/path/to/typescript/bin/tsc` to select another compiler.
If Vim is installed, the application check also verifies resize, quit and drained exit.

To build and check the packages for this machine, name a new output directory:

```sh
python3 scripts/gihon.py --prepare-crate
python3 scripts/native_platforms.py check node --output node-check
```

The command uses the same Gihon products as CI and never cross-compiles. The output contains `bundled/*.tgz` and `npm/*.tgz`.
If a stage fails, run the command again. Gihon repeats only the unfinished stages.
GNU Linux and macOS use the installed Rust, Zig, Node.js, Python, Vim and C++ tools.
For the musl target of a Linux machine, add `--musl`. It needs Docker and a static Zig program.
Zig packages of Linux distributions are usually not static. The check then installs the pinned official build below `target/zig`.
One Alpine container builds the packages.
A second Alpine container has Vim but no build tools or network access. It runs the installed consumers.

For the additional native lifecycle, remote, device and replacement checks, run:

```sh
python3 scripts/gihon_packages.py check --product check_typescript
```

This check targets Linux x86-64 glibc. It builds the SDK, the package and its consumer from the checkout.
See [native SDK checks](client-interfaces.md#check-all-seven-sdks) for the required tools.
It installs the archive outside the checkout and runs the consumer with build tools unavailable.
It covers generated API parity, native event overflow, saturated finalizers, worker teardown and unchanged-client library replacement.
No display server or GPU is required.
See [all-seven-SDK checks](client-interfaces.md#check-all-seven-sdks) for preserved release baselines.

## Migrate existing Node applications

### Choose the correct upgrade path

Version 1.7.0 had two different Node packages:

- `@terminal-engine/node` used the direct Rust addon and camel-case methods.
- `@terminal-engine/native` used the generated C SDK and snake-case methods.

Version 2.0.0 replaces both with the C-backed `@terminal-engine/node`.
The name stays the same for direct-addon users, but its source API changes.
This is not a library-only upgrade. Update application code and its package lock together.
No old runtime aliases or camel-case facade remain.

Install the complete 2.0.0 bundled archive, or the JavaScript archive and matching host-native archive.
Get the Linux x86-64 glibc archive from the [release files](distribution.md#javascript-and-typescript), or [build the packages](#build-and-install).
If the packages are available in your npm registry, pin `@terminal-engine/node` to `2.0.0` and keep optional dependencies enabled.
Remove a direct dependency on `@terminal-engine/native` or an old native package from the application.
Replace any explicitly pinned native dependency with its exact 2.0.0 counterpart.
Do not copy a 1.7.0 `.node` file into the new package.
Restart the application after installation.

For former `@terminal-engine/native` clients, change every import to `@terminal-engine/node`.
The shared generated API keeps its schema-driven shape and explicit handle disposal.
The bundled installation no longer needs `TERMINAL_ENGINE_SDK_PREFIX` at runtime.
Remove that setting unless you deliberately test a [replacement library](#versions-and-library-replacement).
Check the selected SDK's features before using remote, device or directory APIs.

### Port the direct addon

| 1.7.0 direct `@terminal-engine/node` API | Unified 2.0.0 API |
| --- | --- |
| `Session.spawn(options)` | `Session.spawn_with_options(new SpawnOptions({...}), listener)`, or `Session.spawn(program, arguments, columns, rows, listener)` |
| Omitted launch fields | Supply `arguments`, dimensions, `working_directory`, `environment` and `inherit_environment` when constructing `SpawnOptions` |
| Plain policy objects and string enums | Generated records and variants, such as `new TerminalSettings({...})` and `ReplyPolicy.HostManaged` |
| Camel-case fields | Snake-case fields, such as `pending_operation_limit`, `exit_code` and `output_drained` |
| Optional fields absent or `undefined` | Nullable generated fields use `null`; omit constructor fields only when their declaration supplies a default |
| `waitText()` / `waitExit()` return observations | `wait_text()` / `wait_exit()` return owned operations; await `result()`, then `dispose()` |
| `wait(conditionJson, timeout)` | Create an owned `Condition` with `Condition.from_json(conditionJson)`, then call `wait(condition, timeout)` |
| Wait option `{ signal }` | `waitResult(operation, { signal })`, followed by operation disposal |
| `send(bytes)` and receipt fields | `send(bytes, null)` returns an owned receipt with async `start()`, `end()` and `session_id()` |
| Optional revision guard `{ frame }` | `new RevisionGuard({ frame, output: null, signal: null })`; pass `null` for no guard |
| `key(text, enter, guard)` | `key(new KeyInput({...}), guard)` with explicit physical key, action, modifiers and text |
| `paste(bytes)` / `read()` | `paste(bytes, null)` / `read('viewport', 'plain')` |
| `inputDelivery(receipt).state` string | `(await input_delivery(receipt)).state.tag`, such as `Delivered` |
| `EngineError.code === 'TIMED_OUT'` | `error instanceof BindingError && error.tag === 'TimedOut'` |
| `outputLimit` / `takeEvents()` | Optional `EventCollector(limit)` listener and async `take()` |
| Flat events with `kind: 'output'` or `exitCode` | `{ sequence, event }`, with `event.tag === 'Output'` or `event.tag === 'Exit'` and `event.code` |
| `effectiveConfiguration()` / `submitHostReply()` | `effective_configuration()` / `submit_host_reply()` |
| Session-only shutdown | Await shutdown, then dispose every owned handle |

For `key()`, committed text excludes control characters.
Use `PhysicalKey.Enter` with empty text for Enter, not a newline in `KeyInput.text`.
Use `PhysicalKey.Unidentified` for committed text without a known physical key.
Keep receipt disposal for `key()` as well as `send()`.
`paste()` still returns no receipt.

`BindingError.Engine` carries an engine `category` and `detail`; it is not the old `EngineError`.
Handle `EventOverflowError` separately from native errors.
Use generated error tags and enum variants, not automatic uppercase-to-camel-case conversion.
Revisions remain `bigint`. Do not serialize them through ordinary `JSON.stringify`.

Custom condition waits also change ownership.
Replace `await session.wait(conditionJson, 3000, { signal })` with this form:

```javascript
const condition = await te.Condition.from_json(conditionJson);
try {
  const operation = await session.wait(condition, 3000);
  try {
    const observation = await te.waitResult(operation, { signal });
    console.log(observation.text);
  } catch (error) {
    if (!(error instanceof te.BindingError && error.tag === 'Cancelled')) throw error;
  } finally {
    await operation.dispose();
  }
} finally {
  await condition.dispose();
}
```

Here, `conditionJson` is the existing condition JSON and `signal` is the application's `AbortSignal`.
Cancellation leaves the session open. It does not retract admitted input.

Replace `await session.key('', true)` with an explicit Enter event:

```javascript
const receipt = await session.key(new te.KeyInput({
  action: te.KeyAction.Press,
  physical_key: te.PhysicalKey.Enter,
  modifiers: 0, consumed_modifiers: 0, unshifted_codepoint: null,
  text: '', composing: false,
}), null);
try {
  console.log('Admitted bytes:', await receipt.end() - await receipt.start());
} finally {
  await receipt.dispose();
}
```

### Before: direct addon 1.7.0

This complete example waits for a shell, sends one line, and checks the drained exit.
Run it only with the original 1.7.0 direct-addon package.

```javascript
const { Session } = require('@terminal-engine/node');

async function main() {
  const session = await Session.spawn({
    program: '/bin/sh',
    arguments: ['-c', 'printf "ready\\n"; read answer; printf "answer=%s\\n" "$answer"'],
    outputLimit: 4096,
  });
  try {
    await session.waitText('ready', 3000);
    const receipt = await session.send(Buffer.from('hello\n'));
    console.log('Admitted bytes:', receipt.end - receipt.start);
    const final = await session.waitExit(3000);
    if (final.exitCode !== 0 || !final.outputDrained || !final.text.includes('answer=hello')) {
      throw new Error('Shell exchange failed');
    }
    const output = (await session.takeEvents()).filter(event => event.kind === 'output');
    console.log('Output events:', output.length);
  } finally {
    await session.shutdown();
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
```

### After: unified 2.0.0

Save this as `migrate-2.cjs` in an application with the new package installed.
It performs the same exchange and releases each native handle.
The helper consumes one wait result and releases its operation, including on failure.

```javascript
const te = require('@terminal-engine/node');

/** @param {import('@terminal-engine/node').WaitOperation} operation */
async function complete(operation) {
  try { return await operation.result(); } finally { await operation.dispose(); }
}

async function main() {
  const events = new te.EventCollector(4096);
  const session = await te.Session.spawn_with_options(new te.SpawnOptions({
    program: '/bin/sh',
    arguments: ['-c', 'printf "ready\\n"; read answer; printf "answer=%s\\n" "$answer"'],
    columns: 80, rows: 24,
    working_directory: null, environment: {}, inherit_environment: true,
  }), events);
  try {
    await complete(await session.wait_text('ready', 3000));
    const receipt = await session.send(Buffer.from('hello\n'), null);
    try {
      console.log('Admitted bytes:', await receipt.end() - await receipt.start());
    } finally {
      await receipt.dispose();
    }
    const final = await complete(await session.wait_exit(3000));
    if (final.exit_code !== 0 || !final.output_drained || !final.text.includes('answer=hello')) {
      throw new Error('Shell exchange failed');
    }
    const output = (await events.take()).filter(({ event }) => event.tag === 'Output');
    console.log('Output events:', output.length);
  } finally {
    try { await session.shutdown(); } finally { await session.dispose(); }
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
```

Run `node migrate-2.cjs`. It must report `Admitted bytes: 6n` and complete without an error.
The output event count can vary. Do not use that count as a success condition.
For ESM, replace the `require` line with `import * as te from '@terminal-engine/node'` and use `.mjs`.
For TypeScript, use the same import and type the helper parameter as `te.WaitOperation`.

After a source package build, check the example against its included generated declarations:

```sh
"$out/package/node_modules/.bin/tsc" --allowJs --checkJs --noEmit --strict \
  --skipLibCheck --target es2022 --module node16 --moduleResolution node16 \
  --typeRoots "$out/package/node_modules/@types" migrate-2.cjs
```

Use the absolute `out` path from [build and install](#build-and-install).
This checks application calls without rebuilding the native SDK.
Run the packaged-consumer check before deployment, and test on the application's actual Node version and native target.
Exercise cancellation, overflow handling and application-specific permissions as well as a successful shell exchange.
The [cancellation example](#ownership-waits-and-cancellation) shows the new `AbortSignal` contract.
An application that never requests raw output should pass `null` instead of creating an `EventCollector`.

Generated language source APIs remain preview.
This migration does not change the historical 1.7.0 payload or widen the stable C ABI target contract.
