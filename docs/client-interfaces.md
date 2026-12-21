# Client interfaces

## Interactive browser terminal (preview)

Install the WASM tools listed under [browser replay](#browser-replay).
Start the native host from the repository root. Use a disposable command first:

```sh
crates/wasm/build.sh --host
umask 077
token=$(mktemp)
openssl rand -hex 32 > "$token"
printf 'Access token file: %s\n' "$token"
"${CARGO_TARGET_DIR:-target/graphics}/release/terminal-engine-browser-host" --token-file "$token" -- /bin/cat
```

Open the printed loopback URL. Copy the token from the private file into **Access token**.
Choose **Connect** to observe. Choose **Claim writer** to type or resize the PTY.
Each observer can scroll independently. Select text directly in the grid.
Review pasted text before sending it. The host rechecks bracketed paste mode.

The browser never chooses the process. Treat the token as permission to control that process, not just view it.
Keep the token outside the served files. Do not expose the loopback listener through a public proxy.
Changing or deleting the token file revokes access. Stop the host and remove the temporary file after use.

Reattach in the same page to query outstanding input IDs. The client never saves the token or resends input.
A `written` receipt confirms transport delivery, not command execution.
An unknown receipt is not proof of failure. Check application state before repeating a command.
A new connection always needs a fresh writer claim. The host keeps recent receipts in memory, not across process restarts.

The browser requests incremental frames. It acknowledges each frame only after rendering it.
The host references unchanged rows and image data only from the last acknowledged viewport.
Reconnects and grid changes start with a complete snapshot. Clients without delta support still receive full frames.
Slow views skip intermediate updates instead of building a frame queue.
Neither browser mode grants access to host files or shared memory through the graphics protocol.

For browser checks, build the host and run `node crates/wasm/checks/browser.mjs --host PATH_TO_HOST`.
The checks require `agent-browser`, Chromium, Firefox 150 or later, and Python 3.

The `--host` and `--iroh` builds embed the browser assets. The host binary does not need the source tree at runtime.
For development, `cargo run --manifest-path crates/wasm/host/Cargo.toml` reads the built assets from `crates/wasm/example` instead.

### Connect two machines with Iroh

The optional native companion carries HTTP and WebSocket traffic over authenticated QUIC.
The browser still connects to loopback. It does not open a QUIC socket or store a device key.
Use two trusted machines. Reserve the same loopback port on both so the browser origin matches.

1. Run `crates/wasm/build.sh --iroh` on both machines. The commands below assume the release binaries are on `PATH`.
2. On the terminal machine, run `terminal-engine-browser-iroh keygen host.key`.
3. On the browser machine, run `terminal-engine-browser-iroh keygen companion.key`.
4. Exchange only the printed public identities over a trusted channel. Keep each key file private.
5. Start the browser host as above with `--port 8179`. Use a different port on both machines if necessary.
6. On the terminal machine, put the companion identity into `host.json`:

```json
{"key":"host.key","peer":"COMPANION_PUBLIC_ID","gateway":"127.0.0.1:8179","relays":[]}
```

Run `terminal-engine-browser-iroh serve host.json`. Transfer its printed endpoint JSON to the browser machine.
Verify the endpoint identity against the original host identity. Save the verified object as `endpoint.json`.
On the browser machine, create the configuration with `jq`:

```sh
jq '{key:"companion.key",host:.,listen:"127.0.0.1:8179",relays:[]}' endpoint.json > companion.json
terminal-engine-browser-iroh connect companion.json
```

Open the printed URL. Supply the separate browser access token and claim the writer as usual.
Pairing authorizes the tunnel, not the terminal. The serving machine fixes the destination.
Empty relay lists require a reachable direct route. For self-hosted relays, configure the intended relay URLs on both sides before exchanging endpoint data.
Both JSON files accept an optional `"policy":{"failover":{"mode":"fast"}}` field.
With configured relays this reduces the direct-path timeout at the cost of more idle traffic.
Direct-only connections keep the Iroh defaults. Use the same policy at both ends for consistent timing.
The tunnel never replays browser input. After connection loss, reconnect and claim the writer again.

### Embed the browser client

Install the browser SDK with `npm install @reyamira/terminal-engine`.
For offline installation, use `npm install ./reyamira-terminal-engine-VERSION.tgz` with the downloaded version.
The original GitHub 1.2.0 tarball uses the earlier package name. Use the npm package for the imports below.
The application does not need Rust, Zig or the engine checkout.
To build the same package locally, run `npm pack --pack-destination /tmp` from `crates/wasm`.
Use an ES module bundler that copies `new URL(..., import.meta.url)` assets. Serve WASM as `application/wasm`.

```js
import { mountTerminal } from '@reyamira/terminal-engine';
import '@reyamira/terminal-engine/view.css';

const terminal = await mountTerminal(document.querySelector('#pane'), {
  onState(state) {
    claimButton.disabled = state !== 'read-only';
    if (state === 'writer') terminal.focus();
  },
  onNotice(message) { statusLine.textContent = message; },
});
claimButton.onclick = () => terminal.claimWriter();
connectButton.onclick = () => {
  terminal.connect(tokenField.value);
  tokenField.value = '';
};
```

Serve the application and `/attach` from the same trusted origin. The bundled host is a loopback example, not a public file server.
Each mount owns its viewport, input and paste dialog unless the application supplies those controls.
Use `disconnect()` for a temporary interruption and `dispose()` when removing the pane.
The host releases disconnected views even when the ordinary command queue is full.
On SIGINT or SIGTERM, the host shuts down the session before it finishes draining HTTP connections.
The client retains unresolved input IDs until disposal. It never persists them across page reloads.

### Choose browser limits

Use `terminal-engine-browser-host --help` for defaults, ranges and byte units.
For example, `--max-columns 320 --max-rows 140 --graphics-inline-bytes 0` allows larger text grids without image transfer.
`--max-pending-inputs` limits browser input. Terminal replies have separate capacity and keep their place in the write order.
The host enforces the policy. Read `terminal.limits` after attachment or supply `onLimits` to configure application controls.
Budget for JSON and base64 overhead separately from decoded image bytes. The host disconnects a peer rather than truncating a frame.
Replay retains its independent 32,768-cell import limit.

## Live browser output (preview)

After initializing the WASM module, create `new LiveTerminal(columns, rows)`.
Pass ordered output to `feed(Uint8Array)` in chunks of at most 64 KiB.
Chunks can split escape sequences and UTF-8. Call `resize(columns, rows)` on confirmed host resize.
Use `JSON.parse(terminal.frame())` once per paint, not once per packet.
The frame uses replay cell geometry; playback time and exit status are not live session signals.
Call `free()` on disposal. This parser neither connects to a host nor authorizes input.

## Browser-local sessions

Use `mountLocalTerminal` from `@reyamira/terminal-engine/local` with browser SDK 1.3.1 or later.
Use `mountTerminal` instead for an authenticated connection to a native PTY.

Supply a `LiveTerminal`, a backend, and a viewport inside the terminal container.
The SDK captures keyboard input at the viewport and asks for confirmation before sending pasted text.
The backend handles line editing, commands, and echo. Do not echo keys in the renderer.

```js
import { mountLocalTerminal } from '@reyamira/terminal-engine/local';
import init, { LiveTerminal } from '@reyamira/terminal-engine/wasm';

await init();
const terminal = new LiveTerminal(80, 24);
const session = mountLocalTerminal(container, {
  viewport, terminal, backend,
  onFrame: json => draw(JSON.parse(json)),
  onExit: code => console.log('Session ended', code),
  onError: message => console.error(message),
});
```

Implement `LocalBackend` for your runtime. In `start(events)`, connect the output stream to `events.write(bytes)`.
Pass input strings from `send(data)` to the runtime. Forward `resize(columns, rows)` in the order your runtime expects.
Use `events.error(message)` for a recoverable error. Call `events.exit(code)` to end the session.
Exit stops input and preserves the last scheduled frame. It does not dispose the backend.
Stop the runtime and release its resources in `dispose()`.

Click the viewport or call `session.focus()` to start typing. Shift+Tab moves focus out of the terminal.
If the runtime supports bracketed paste, keep `viewport.dataset.bracketedPaste` set to `'true'` while that mode is active.
The SDK rejects a paste if the mode changes during review or if the text contains terminal control characters.
It permits tabs, carriage returns and line feeds. Use `onError` to display rejection messages.

Call `session.resize(columns, rows)` to update both sides.
When unmounting, call `session.dispose()` before `terminal.free()`.

### Draw with WebGPU

Supply a `surface` instead of `onFrame` to let the SDK draw. One canvas then holds text, images and your own graphics.

```js
import { mountLocalTerminal } from '@reyamira/terminal-engine/local';
import { createWebGpuSurface, WebGpuUnavailableError } from '@reyamira/terminal-engine/webgpu';
import { createTextSurface } from '@reyamira/terminal-engine/text';
import init, { LiveTerminal } from '@reyamira/terminal-engine/wasm';

await init();
const terminal = LiveTerminal.withOptions(80, 24, {
  scrollbackLines: 5000,
  imageBytes: 32 * 1024 * 1024,
});
const font = { family: '"JetBrains Mono", monospace', size: 16 };
let surface;
try {
  canvas.dataset.terminalGrid = '';
  surface = await createWebGpuSurface({ canvas, terminal, font });
} catch (error) {
  if (!(error instanceof WebGpuUnavailableError)) throw error;
  canvas.remove();
  surface = createTextSurface({ viewport, terminal, font });
}
const session = mountLocalTerminal(container, { viewport, terminal, surface, backend });
```

Put the canvas inside `viewport`, and give `viewport` a size. The container needs `position: relative`.
The mount follows the size of the viewport and the display density. It resizes the terminal and calls `backend.resize`.
When unmounting, call `session.dispose()`, `surface.dispose()` and `terminal.free()` in that order.

The mount also supplies the browser behavior that a canvas lacks:

- Drag, double-click and triple-click select cells, words and lines. Hold Alt to select a rectangle.
- The browser's copy command copies the selection, including rows outside the viewport.
- The wheel and Shift+PageUp scroll history. In a full-screen program, the wheel sends arrow keys.
- Mouse reporting uses SGR coordinates. Hold Shift to select text while a program reports the mouse.
- IME composition appears at the cursor. The backend receives only the committed text.
- A visually hidden element contains the readable screen text. The SDK does not announce new output.

Set `captureScroll: false` to keep wheel scrolling for the page.
The text surface has no colors, cursor or images, but it accepts the same input.

#### Add application graphics and effects

`below` and `above` receive the frame's command encoder and texture view. Use `loadOp: 'load'` and pipelines that target `PAINT_FORMAT`.
Cells with the default background are transparent to graphics drawn by `below`.
`geometry` gives the grid origin and cell size in canvas pixels, so graphics can align with text.

```js
surface = await createWebGpuSurface({
  canvas, terminal, device,
  onDevice(device) { pipeline = createPipeline(device, PAINT_FORMAT); },
  below({ encoder, view, geometry, time }) { drawScene(encoder, view, geometry, time); },
  effects: [`fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32> {
    return vec4<f32>(color.rgb * (0.9 + 0.1 * sin(effect.time_seconds)), color.a);
  }`],
});
```

Effects use the same WGSL contract as the [native renderer](rendering.md). Supply only trusted source, never terminal output.
The surface draws when the terminal changes. For animation, call `surface.invalidate()` once for each animation frame.

Pass `device` to share your application's `GPUDevice`. Without it, the surface requests and owns one.
After device loss, an owned device recovers by itself. For a shared device, call `surface.recover(replacement)` from `onDeviceLost`.
`onDevice` runs again after each recovery so that you can rebuild your pipelines.

#### Read packed frames in another renderer

`FrameReader` from `@reyamira/terminal-engine/packed` supplies only the rows that changed after your last successful draw.

```js
const reader = new FrameReader(terminal);
reader.read(frame => {
  if (frame.change === 'full') resetGrid(frame.columns, frame.rows);
  frame.changedRows.forEach((row, index) => {
    for (let column = 0; column < frame.columns; column++) {
      const at = (index * frame.columns + column) * CELL_WORDS;
      drawCell(row, column, cellText(frame, at), cellForeground(frame.cells, at));
    }
  });
  moveCursor(frame.cursor);
});
```

The arrays borrow WASM memory. Use them before the callback returns, and before you read image pixels.
A change of `state` has no cells: only the cursor, modes or scroll position moved. A resize or an unknown revision gives a `full` frame.
When `placements` is not null, it is the complete list of visible images.
Cache textures by `imageId` and `generation`. Read pixels with `terminal.imagePixels(imageId)` only when the generation is new.
Several readers can follow one terminal. `terminal.frame()` still returns complete JSON frames.

#### Connect a browser shell

`LocalBackend` does not depend on a particular shell. For an interpreter with an `execute(line)` function, start from
`crates/wasm/example/command-backend.js`, which adds a minimal line editor. A runtime with its own terminal input needs only an adapter.
Build the SDK, serve `crates/wasm` as described below, and open `/example/local.html` for a complete integration.
Run `node crates/wasm/checks/webgpu.mjs` to test it in Chrome on your GPU. Add `--software` for a computer without one.

#### Limits

`scrollbackLines` accepts up to 100,000 lines. Ghostty removes history in pages, so slightly more can remain.
`imageBytes` limits decoded images for each screen. Images arrive only as inline data, never from files or shared memory.
Without `withOptions`, a terminal keeps no history and no images.
The canvas draws a steady cursor and ignores blinking text. It does not draw ligatures.

## Browser replay

The offline player renders portable recording JSON and asciicast v2.
It does not start a PTY, restore native checkpoints, or connect to the interactive host.
The Canvas replay example supports seeking and resize events, not images or scrollback.

With the [native inputs](distribution.md#source-bundles-and-offline-consumers) available, run:

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked --root target/wasm-bindgen-0.2.130
crates/wasm/build.sh
node crates/wasm/checks/replay.mjs
python3 -m http.server 8179 --bind 127.0.0.1 --directory crates/wasm
```

Open `http://127.0.0.1:8179/example/` and select a recording.

## Host-native Swift and Kotlin

Run `bash crates/bindings/package-native.sh swift --remote` for a local SwiftPM dependency.
Keep the generated `lib` directory with the package.
For Kotlin/JVM, set `JNA_JAR` and run `bash crates/bindings/package-native.sh kotlin --remote`.
Include the generated jar, JNA and Kotlin standard library on the classpath.
These packages target the build host, not iOS or Android.

## Native Node.js

Run `npm --prefix crates/node run build` with the native inputs configured.
This builds a napi-rs addon, the JavaScript package and a host-specific binary package under `crates/node/dist`.
Run `npm --prefix crates/node run test:package` to test an installed package pair.
The addon provides direct access to local PTYs. Only use it from trusted code.
See the [Node.js guide](node.md) for offline installation, runnable examples and lifecycle rules.

After building the addon, compare the same PTY scenarios across the four native clients:

```sh
python3 crates/bindings/conformance/run.py --languages python swift kotlin node
```

The checks compare UTF-8 input, accepted byte ranges, delivery, resize, errors and child exit status.

## Experimental C consumer

Run `bash crates/bindings/examples/interop/run-proof.sh` to exercise local PTYs from C.
This example tests native access without relying on UniFFI internals.
The example header does not define a stable ABI. Do not ship it as an engine SDK.
Use the [operation clients](#typed-operations-and-typescript) for host-managed sessions and permission checks.

## Generated Python

Generate Python from the built UniFFI library with `crates/bindings/generate-bindings.sh --remote python`.
The generated API uses native typed records for terminal intelligence, semantic events, commands, and document pages.
Child reports remain untrusted data.

`RemoteClient.semantic_snapshot()` returns current host evidence and a snapshot.
`RemoteClient.subscribe_semantic(since)` creates an independent cursor without a background reader.
Call `next(timeout_ms)` for one bounded page.
A timeout or failed read does not advance the cursor.
Persist `cursor()` to resume later.
Call `cancel()` to cancel pending subscription reads without closing the remote client.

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
Use `encodeWire` and `decodeWire` from `crates/operations/typescript/wire-codec.ts`
before any other JSON conversion. The host tools archive includes this file beside the generated clients.
The codec requires `JSON.rawJSON` and JSON reviver source text, available in Node 22+.
It preserves wide integer tokens as `bigint` and rejects unsafe integer `number` inputs.
`decodeWire` returns `unknown`; check the envelope and payload before unwrapping.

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
