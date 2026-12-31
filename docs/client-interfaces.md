# Client interfaces

## Interactive browser terminal (preview)

Use the [published browser host](#browser-host-archive) on Linux x86-64 with glibc. Set `host` to the extracted `bin/terminal-engine-browser-host` path.
For a source build, install the [WASM tools](#browser-replay) and run `crates/wasm/build.sh --host` from the checkout root.
Then set `host` to `${CARGO_TARGET_DIR:-target/packaging}/release/terminal-engine-browser-host`.

Use a disposable command first:

```sh
umask 077
token=$(mktemp)
openssl rand -hex 32 > "$token"
printf 'Access token file: %s\n' "$token"
"$host" --token-file "$token" -- /bin/cat
```

Open the printed loopback URL. Copy the token from the private file into **Access token**.
Choose **Connect** to observe. Choose **Claim writer** to type or resize the PTY.
Each observer can scroll independently. Select text directly in the grid.
Review pasted text before sending it. Each CRLF, CR or LF becomes one line break before the review. The host rechecks bracketed paste mode.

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

1. Extract the [browser host archive](#browser-host-archive) on each machine, or build from source with `crates/wasm/build.sh --iroh`.
   Put both binaries on `PATH`.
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

Install the [browser SDK from npm](https://www.npmjs.com/package/@reyamira/terminal-engine) with `npm install @reyamira/terminal-engine`.
For offline installation, get `reyamira-terminal-engine-VERSION.tgz` and `SHA256SUMS` from the [same release](https://github.com/reyamira/terminal-engine/releases/latest).
Verify the archive with `sha256sum --check --ignore-missing SHA256SUMS`.
Run `npm install --offline ./reyamira-terminal-engine-VERSION.tgz` with the actual version.
The original GitHub 1.2.0 tarball used an earlier package name.
The application does not need Rust, Zig or the engine checkout.
From the checkout root, use `bash crates/wasm/package.sh /tmp` to build and pack both WASM modules and their notices.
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
Disposal is final, including when a state callback tries to reconnect.
The host releases disconnected views even when the ordinary command queue is full.
On SIGINT or SIGTERM, the host shuts down the session before it finishes draining HTTP connections.
The client retains unresolved input IDs until disposal. It never persists them across page reloads.

### Browser host archive

If you use the npm SDK, run `npm ls @reyamira/terminal-engine` in your project to find its installed version.
Choose the matching `vVERSION` from [GitHub releases](https://github.com/reyamira/terminal-engine/releases).
If you only use the embedded client, choose the latest stable release.
Download `terminal-engine-browser-host-VERSION-x86_64-unknown-linux-gnu.tar.gz` and `SHA256SUMS` from that release.
Verify the archive with `sha256sum --check --ignore-missing SHA256SUMS`.
Extract it and run the binaries under `bin/`. Check `PLATFORM.txt` for the required shared libraries and glibc version.
The archive includes `terminal-engine-browser-host` with the embedded interactive browser client and `terminal-engine-browser-iroh` for the optional tunnel.
For app-owned WebGPU rendering, use the separate [browser npm package](#draw-with-webgpu).
From a checkout, `bash crates/wasm/host/package.sh DIR` builds the same archive.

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
The terminal encodes keys, mouse reports and pastes with the modes that the program selected in its output.
Pass all runtime output to `events.write`, including mode changes. The SDK reads bracketed paste from the terminal, not from `viewport.dataset`.

Before the review, the SDK changes each CRLF, CR or LF in a paste to one line feed. The review shows the text that the SDK sends.
With bracketed paste, the runtime receives those line feeds. Otherwise, it receives a carriage return for each one, as if the user pressed Enter.
The SDK rejects a paste if the mode changes during review or if the text contains terminal control characters.
It permits tabs and line breaks. Use `onError` to display rejection messages.

Input follows Ghostty's key encoding. For example, Shift+Enter and Ctrl+[ send extended sequences, not a plain Return or Escape.

If you pass your own object as `terminal`, it must also provide these `LiveTerminal` members. Forward them to the `LiveTerminal` that receives the output:

| Member | Result |
| --- | --- |
| `bracketedPaste` | Whether the program enabled bracketed paste |
| `encodeKey(code, key, action, modifiers, consumedModifiers, text)` | Input for a key press, repeat or release. For committed text, pass empty `code` and `key` |
| `encodeMouse(action, button, column, row, columnFraction, rowFraction, modifiers)` | A mouse report. Pass every press and release |
| `encodePaste(text, reviewedBracketed)` | Input for an approved paste. It throws if bracketed paste changed after the review |

The three methods return a string for `LocalBackend.send`. An empty string means that there is nothing to send.
Modifier bits are Shift 1, Control 2, Alt 4 and Meta 8. Columns and rows start at zero.
You can also call these methods without a mount. They do not ask for confirmation or change line breaks to one form, so do both before `encodePaste`.

Call `session.resize(columns, rows)` to update both sides.
When unmounting, call `session.dispose()` before `terminal.free()`.

### Draw with WebGPU

Supply a `surface` instead of `onFrame` to let the SDK draw. The native engine renderer runs in the browser,
so one canvas holds text, images and your own graphics. Use a secure context, such as HTTPS or a loopback development origin.

```js
import { mountLocalTerminal } from '@reyamira/terminal-engine/local';
import { createTextSurface } from '@reyamira/terminal-engine/text';
import init, { LiveTerminal } from '@reyamira/terminal-engine/wasm';
import { createWebGpuSurface, createWebGpuTerminal, FontLoadError, JAPANESE_RANGES, WebGpuUnavailableError }
  from '@reyamira/terminal-engine/webgpu';

const limits = { scrollbackLines: 5000, imageBytes: 32 * 1024 * 1024 };
const fonts = ['/fonts/latin.ttf', '/fonts/latin-bold.ttf', { source: '/fonts/japanese.otf', ranges: JAPANESE_RANGES }];
let terminal, surface;
try {
  terminal = await createWebGpuTerminal(80, 24, limits);
  canvas.dataset.terminalGrid = '';
  surface = await createWebGpuSurface({ canvas, terminal, fonts });
} catch (error) {
  if (!(error instanceof WebGpuUnavailableError || error instanceof FontLoadError)) throw error;
  canvas.remove();
  terminal?.free();
  await init();
  terminal = LiveTerminal.withOptions(80, 24, limits);
  surface = createTextSurface({ viewport, terminal });
}
const session = mountLocalTerminal(container, { viewport, terminal, surface, backend });
```

The WebGPU module is a separate download. The SDK checks for a GPU adapter before it requests the module.
If you use only the base module, or no WebGPU adapter is available, the WebGPU module is not downloaded.
Create the terminal with `createWebGpuTerminal`, because the renderer reads it in the same WASM memory.

Put the canvas inside `viewport`, and give `viewport` a size. The container needs `position: relative`.
The mount follows the size of the viewport and the display density. It resizes the terminal and calls `backend.resize`.
The canvas covers whole cells. The mount gives the rest of the viewport the terminal's background color.
When unmounting, call `session.dispose()`, `surface.dispose()` and `terminal.free()` in that order.

The mount also supplies the browser behavior that a canvas lacks:

- Drag, double-click and triple-click select cells, words and lines. Hold Alt to select a rectangle.
- The browser's copy command copies the selection, including rows outside the viewport.
- The wheel and Shift+PageUp scroll history. In a full-screen program, the wheel sends arrow keys.
- Mouse reporting supports SGR, SGR-pixel and urxvt coordinates. Hold Shift to select text while a program reports the mouse.
- IME composition appears at the cursor. The backend receives only the committed text.
- A visually hidden element contains the readable screen text. The SDK does not announce new output.

Set `captureScroll: false` to keep wheel scrolling for the page.
The text surface has no colors, cursor or images, but it accepts the same input.

#### Supply fonts

A browser does not give WASM its installed fonts. Supply uncompressed TrueType or OpenType files as URLs, bytes or functions.
WOFF and WOFF2 are not supported. Let your server compress the files with Brotli or gzip instead.

The first font sets the cell size. Later fonts are fallbacks, in order. A bold or italic file of the first family supplies that style.
Without such a file, the renderer makes bold and italic shapes from the regular font.
A font with `ranges` loads only when one of its characters appears. Until then, that text shows a missing-glyph box.

If the first font does not load, `createWebGpuSurface` rejects with `FontLoadError`.
Any other font that fails goes to `onError`, and text continues without it.
Call `surface.retryFonts()` to try failed fonts again, or `surface.setFonts(fonts)` to replace all files.

Make small files from fonts that you can distribute. This needs fontTools:

```sh
crates/wasm/subset-fonts.py --latin NotoSansMono-Regular.ttf --latin-bold NotoSansMono-Bold.ttf \
  --japanese NotoSansCJK-Regular.ttc
```

| File from Noto fonts | Coverage | Brotli size |
| --- | --- | ---: |
| `latin.ttf` | Latin, Greek, Cyrillic, punctuation, currency, arrows, symbols | 109 KB |
| `latin-bold.ttf` | The same characters in bold | 112 KB |
| `japanese.otf` | JIS X 0208 and half-width katakana, regular weight | 1,401 KB |

JIS X 0208 has the kana and 6,355 kanji of ordinary text. Rare names can need characters outside it.
The renderer draws box, block, Braille and Powerline symbols itself, so fonts do not need them.
No emoji font is included. Add one to `fonts` if your output needs emoji.

#### Animate a block of terminal text

On a WebGPU surface, print a static block first. Then register only the cells that should move.
The renderer draws the animation with terminal glyphs. Selection, copy, search and the readable text still use the printed block.
This example starts at column zero. Each line, including its label, must fit without wrapping.

```js
// write sends a string through the local backend's events.write(new TextEncoder().encode(text)).
const lines = ['[---]  receiver', '[---]  sender'];
write(lines.join('\r\n') + '\r\n');
const meter = surface.animateCells({
  column: 0, row: { fromCursor: -lines.length }, columns: 5, rows: lines.length,
  intervalMs: 50,
  frame(elapsedMs) {
    const level = Math.floor(elapsedMs / 250) % 4;
    const bar = n => `\x1b[38;2;45;215;192m[${'#'.repeat(n)}${'-'.repeat(3 - n)}]\x1b[0m`;
    return [bar(level), bar(3 - level)];
  },
});
write('Ready\r\n$ ');
// Call meter.dispose() when the animation is no longer needed.
```

`mountLocalTerminal` feeds output synchronously. Register after the final CRLF, before printing the prompt. No paint or flush wait is necessary.
For an asynchronous backend, register when the terminal has received the block.
`fromCursor` counts physical rows from the live cursor, even when printing scrolled the grid or the user is reading history.
A numeric `row` counts from the top of the live grid. Negative rows refer to retained history.

Each frame must contain the exact number of rows and printable ASCII cells. Each row starts with the terminal foreground.
Only truecolor foreground (`ESC[38;2;R;G;Bm`) and reset (`ESC[39m` or `ESC[0m`) are accepted.
Each encoded row can contain at most `32 * columns + 16` characters, including escapes.
One surface accepts up to 32 regions, 256 rows per region and 131,072 cells total. The newest frame registration wins at overlaps.

The mount uses `surface.nextDeadline` to schedule frames. A custom render loop must also draw after scrolling or changing the terminal.
The callback stops when the whole block leaves the viewport or the alternate screen opens.
It resumes on return. `elapsedMs` includes hidden time. The renderer clips partially visible rows.
The region expires if it loses a row, detects changed text or no longer forms a rectangle after reflow.
Identical text written between draws can look unchanged. Dispose the handle before replacing a block.
On a text-only surface, leave the static block in place.

Try `signal` in `/example/local.html`. Run `seq 100` and scroll back to the meter. Run `mail` to switch screens.

#### Add application graphics and effects

`below` and `above` draw into transparent layers under and over the cells. Use the given encoder and view with `loadOp: 'load'`.
Pipelines must target `PAINT_FORMAT`. Colors are premultiplied. Cells with the default background show the lower layer.
`geometry` gives the grid origin and cell size in canvas pixels, so graphics can align with text.

```js
import { createWebGpuSurface, PAINT_FORMAT } from '@reyamira/terminal-engine/webgpu';

surface = await createWebGpuSurface({
  canvas, terminal, fonts,
  deviceRequest: { features: ['float32-filterable'], limits: { maxBindGroups: 4 } },
  onDevice(device) { pipeline = createPipeline(device, PAINT_FORMAT); },
  below({ encoder, view, geometry, time }) { drawScene(encoder, view, geometry, time); },
  effects: [`fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32> {
    return vec4<f32>(color.rgb * (0.9 + 0.1 * sin(effect.time_seconds)), color.a);
  }`],
});
```

The surface keeps one full-size texture for each callback you supply. Omit unused callbacks to save memory.
Terminal output redraws only its own rows and does not call your functions.
Call `surface.invalidate()` when your graphics change, for example once for each animation frame.
A frame uses one terminal submission, plus one submission when your graphics change.

Effects use the same WGSL contract as the [native renderer](rendering.md) and cover text, images and your graphics.
Supply only trusted source, never terminal output. Effects redraw the complete grid on each draw.
`surface.setEffects(sources)` compiles while the previous effects continue to draw. If calls overlap, the last one wins.

#### Share the device

The engine creates the `GPUDevice` and shares it through `onDevice` and `surface.device`. It cannot use a device that you created.
Use `deviceRequest` for the features and limits that your graphics need. Unknown names reject with an ordinary error.
A request that the GPU cannot satisfy rejects with `WebGpuUnavailableError` and the code `no-device`.

You can submit your own command encoders to `device.queue` at any time. You cannot record into the engine's encoder.
Submit work that a layer depends on before the next `render`. Queue order then keeps the result correct.
Do not call `device.destroy()`. By default, `surface.dispose()` releases the private device and everything you created on it.

Create a separate terminal for each canvas with `createWebGpuTerminal`.
To share one device across those canvases, pass the same `WebGpuPool` to each surface:

```js
import { WebGpuPool, createWebGpuSurface } from '@reyamira/terminal-engine/webgpu';

const pool = new WebGpuPool();
const surfaces = await Promise.all(panes.map(({ canvas, terminal }) =>
  createWebGpuSurface({ canvas, terminal, fonts, pool })));
```

Pass any device request to `new WebGpuPool(deviceRequest)` instead of individual surfaces.
The pool shares pipelines and, for matching font bytes and text settings, font and glyph caches.
Each pane keeps its own terminal, canvas, input, selection and effects.
When hiding a pane, set `surface.suspended = true` to pause drawing, animations and the local mount's text mirror.
The terminal still accepts output and resizes. An explicit `onFrame` callback still receives frames.
Set `surface.suspended = false` to display the current output. Losing focus does not suspend a pane.

Suspension keeps the last frame and its textures ready for a quick return.
If a pane will stay hidden, you can also call the experimental `surface.evict()` while it is suspended.
This clears the canvas and releases its large drawing targets without closing the terminal or flushing shared caches.
It returns `true` on eviction and `false` for an active, already evicted or disposed surface.
The terminal keeps processing output and resizes. Cell animations keep their anchors unless terminal changes remove the anchored cells.

On resume, the first draw rebuilds the targets and redraws the whole grid, including your graphics.
During synchronized output, the canvas stays empty until the application ends the update or the original timeout expires.
If you drive drawing yourself, wait for `render()` to return `true` before revealing the canvas.
Continue to handle output, `onInvalidate` and `nextDeadline` while you wait.

Dispose the mount, then the surface, then free its terminal. Release any application-owned pane resources yourself.
The last surface releases the device. You can use the same pool again.
Device loss affects every pane in the pool. They share one replacement device, but each runs its own callbacks.

After device loss, the surface calls `onDeviceLost`, creates a replacement and calls `onDevice` again.
Create every pipeline, buffer and texture again in `onDevice`. Fonts, effects and terminal contents return by themselves.
Drawing resumes when `onDevice` finishes. Output, resizes and font changes in the meantime are kept.
If recovery fails, `onError` receives the error and the canvas stops updating. Input and readable text continue to work.
Offer a control that calls `surface.recover()` to try again. The local example shows one.

A successful first frame does not prove that the GPU will stay available. A browser can withdraw it at any time.
Handle a `WebGpuUnavailableError` from `onError` as carefully as one from `createWebGpuSurface`.
After repeated GPU crashes, Chrome refuses new devices for a while. In one test, a retry succeeded after two minutes without a reload.
A mounted terminal cannot change its surface. To switch to the text surface, dispose the session and mount again.
`session.dispose()` also disposes the backend, so keep any shell state that you need outside it.

#### Draw a standalone workspace scene

Use `createWebGpuHostSurface` for a canvas without a terminal or fonts.
The published browser SDK includes standalone host surfaces, placement helpers and glyph coverage from version 2.4.0.
Keep a fresh-login scene in the pane's existing `HostScene`.
Use a standalone surface for a workspace-wide title or returning transition.
The application owns layout, borders, animation, title art, shaders, input and fallback policy.

```js
import { createWebGpuHostSurface, WebGpuPool } from '@reyamira/terminal-engine/webgpu';

const pool = new WebGpuPool();
// Pass this pool to every terminal pane sampled by drawTitle.
const title = await createWebGpuHostSurface({
  canvas: workspaceCanvas, pool,
  onDevice: prepareTitleResources,
  draw: drawTitle,
  onError: showGraphicsError,
});
title.resize(workspaceWidth, workspaceHeight, devicePixelRatio);
title.onInvalidate = scheduleWorkspaceDraw;
// In the application's scheduled frame:
title.render({ time: performance.now() / 1000 });
```

Call `resize(cssWidth, cssHeight, pixelRatio?)` before the first draw and after each size or density change.
`geometry` contains backing-pixel dimensions and the effective density, clamped to device limits.
Zero-area, suspended and unready surfaces do not draw.
Call `invalidate()` when scene content changes; the SDK does not start an animation loop.
`resize` rejects non-finite or negative sizes and non-finite or non-positive density with `RangeError`.

`draw(scene)` must record synchronously with the supplied encoder.
The SDK clears `scene.view` to transparent before calling it.
Use `loadOp: 'load'`, target `scene.format` (`PAINT_FORMAT`), and write linear premultiplied color.
The SDK submits the encoder and resolves the result to the premultiplied canvas.
Do not finish or submit that encoder yourself.
Unchanged scenes return `false` from `render()`. A synchronous draw error propagates and leaves the scene ready to retry.

`ready`, `device`, `suspended`, `recover()` and device callbacks follow the terminal surface contract.
Recreate resources in `onDevice`; discard results from stale asynchronous setup.
Call `dispose()` when removing the scene. The last terminal or standalone pool lease releases the device.

#### Place submitted cells and sample glyph coverage

`pane.submittedFrame` is a frozen `SubmittedFrame` with `revision` and `geometry`.
It describes the last complete grid actually submitted, not a pending fit or held synchronized update.
Revisions increase across recovery. Skipped draws keep the last valid frame.
Before the first submission, and after eviction, device loss or disposal, the value is `null`.

Build a `Placement` from that geometry and the complete displayed canvas content rectangle.
Use workspace pixels for `rect` and optional `clip`, including any application scale or translation.
The SDK does not maintain a layout registry.

```js
import { cellToWorkspace, workspaceToCell } from '@reyamira/terminal-engine/webgpu';

const frame = pane.submittedFrame;
if (frame) {
  const placement = { geometry: frame.geometry, rect: paneContentRect, clip: paneClipRect };
  const anchor = cellToWorkspace(placement, 3.5, 2);
  const cell = workspaceToCell(placement, pointerX, pointerY);
}
```

Both helpers preserve fractional cell coordinates and scale each axis from backing pixels to `rect`.
Empty geometry or rectangles return `null`. Grid, rectangle and clip bounds exclude their right and bottom edges.
Forward mapping returns `visible: false` outside those bounds; inverse mapping returns `null`.

Call `pane.acquireGlyphCoverage({ onChange })` to acquire a `GlyphCoverageLease`.
The first lease requests a complete repaint and wakes an existing mount without replacing `onInvalidate`.
No mask work occurs without a lease. Multiple leases share one retained mask.
The last `dispose()` immediately releases it.

`lease.current` is a frozen `GlyphCoverageFrame`, or `null` when no valid complete mask exists.
It adds `fonts: 'pending' | 'settled' | 'failed'` to the submitted revision and geometry.
Font state tracks relevant visible text, not the font's complete character repertoire.
Fallback replacement stays pending until its pixels are submitted.
Failed loads notify without new pixels; `retryFonts()` can settle them.
`onChange` coalesces publications, revisions, invalidations and relevant font changes into microtask notifications.
Read `lease.current` in the callback. Disposing a lease cancels its queued notification.

During a standalone `draw(scene)`, call `scene.sample(lease)` for a `GlyphCoverageSample` or `null`.
Use the same pool for that scene and the terminal pane. A foreign pool is rejected.
Loss, incompatible geometry or configuration, eviction and disposal invalidate coverage.
Recovery requests a new complete mask.
Sample `.r` from the `r8unorm` view; do not retain the view beyond the synchronous callback.
Calling `scene.sample` after the callback returns throws.
There is no raw texture, atlas access or CPU readback API.

Coverage contains actual glyph alpha before pane occlusion, including color glyphs, wide and combining text, Japanese fallback and procedural grid symbols.
It excludes backgrounds, cursor, decorations, images, application layers and effects. Blank terminal content is valid.
Coverage never publishes partial synchronized output.
Panes have no atomic shared revision. Match each sample's geometry and revision to its own placement.
To freeze a transition, compose clipped samples into an application-owned GPU texture during one draw.
Retain that texture until the application finishes the transition; release source leases after submission.

Public types include `WebGpuHostSurface`, `WebGpuHostSurfaceOptions`, `WebGpuHostScene`, `WebGpuHostGeometry`, `SubmittedFrame`, `Placement`, `WorkspaceRect`, `WorkspacePoint` and `GridCell`.
Coverage types are `GlyphCoverageLease`, `GlyphCoverageOptions`, `GlyphCoverageFrame`, `GlyphCoverageFontState` and `GlyphCoverageSample`.

#### Read packed frames in another renderer

`FrameReader` from `@reyamira/terminal-engine/packed` supplies only the rows that changed after your last successful draw.
It works with terminals from both modules.

```js
import { FrameReader, CELL_WORDS, cellText, cellForeground } from '@reyamira/terminal-engine/packed';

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

#### Track a primary-screen image

`imageInfo(id)` and `imagePixels(id)` look up the ID on the active screen only.
An alternate-screen program can hide the primary image or use the same ID for another image.
Neither case means the primary image was deleted. Check `frame.modes.alternateScreen` before deciding to stop tracking it.

This example tracks one placement of `imageId`. Call `updateOverlay` on each draw.
`setOverlay(undefined)` clears the overlay without stopping it. `stopTracking()` ends the animation.

```js
const imageReader = new FrameReader(terminal);
let alternate = false;
let placement;

function updateOverlay() {
  imageReader.read(frame => {
    alternate = frame.modes.alternateScreen;
    if (alternate) placement = undefined;
    else if (frame.placements !== null) {
      placement = frame.placements.find(item => item.imageId === imageId);
    }
  });
  setOverlay(placement);
  if (!alternate && !placement && !terminal.imageInfo(imageId)) stopTracking();
}
```

Keep the screen flag between draws. `FrameReader.read` skips the callback when nothing changed.
A stored image can also scroll out of view. In that case, `imageInfo` still returns its metadata.

#### Connect a browser shell

`LocalBackend` does not depend on a particular shell. For an interpreter with an `execute(line)` function, start from
`crates/wasm/example/command-backend.js`, which adds a minimal line editor. A runtime with its own terminal input needs only an adapter.

For a real shell, `crates/wasm/example/bashkit` runs [Bashkit](https://github.com/everruns/bashkit) with line editing, pipes, `vi` and images.
Its `backend.js` is the complete adapter. Copy it into your application. Bashkit is a dependency of that example only, not of the SDK.
Run `npm ci` in `crates/wasm/example/bashkit`, then open `/example/bashkit/` on the local server. The check is `node crates/wasm/checks/bashkit.mjs`.

Build the SDK and the font files above, serve `crates/wasm` as described below, and open `/example/local.html` for a complete integration.
Run `node crates/wasm/checks/webgpu.mjs` to test it in Chrome on your GPU. Add `--software` for a computer without one, or `--firefox` for the renderer checks in Firefox.
The renderer checks have run in Chrome and Firefox on Linux. Check WebGPU on the browser and device that you deploy. Safari is not tested.

#### Limits

`scrollbackLines` accepts up to 100,000 lines. Ghostty removes history in pages, so slightly more can remain.
`imageBytes` limits decoded images for each screen. Images arrive only as inline data, never from files or shared memory.
Without `withOptions`, a terminal keeps no history and no images.

## Browser replay

The offline player renders portable recording JSON and asciicast v2.
It does not start a PTY, restore native checkpoints, or connect to the interactive host.
The Canvas replay example supports seeking and resize events, not images or scrollback.

With the [native build inputs](development.md#build-and-examples) available, run:

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked --root target/wasm-bindgen-0.2.130
export WASM_BINDGEN="$PWD/target/wasm-bindgen-0.2.130/bin/wasm-bindgen"
crates/wasm/build.sh --base
node crates/wasm/checks/replay.mjs
python3 -m http.server 8179 --bind 127.0.0.1 --directory crates/wasm
```

For the WebGPU examples, run `crates/wasm/build.sh` without `--base` to build both modules.

Open `http://127.0.0.1:8179/example/` and select a recording.

## Native Node.js

Use the `@terminal-engine/node` release tarball for the generated JavaScript and TypeScript API over the [shared C SDK](#native-c-sdk).
Node.js 18 or later is required. CommonJS and ESM use the same runtime.
The package includes local sessions, observers and documents, plus remote, device and directory APIs from its full SDK profile.
Available APIs do not grant remote access, writer ownership or device approval.
Only load trusted native packages.
See the [Node.js guide](node.md) for build commands, offline installation, migration and lifecycle rules.

## Native C SDK

The C, Python, Node.js and Go SDKs target Linux x86_64 with glibc 2.39 or newer. Other targets are not tested or packaged.
Version 1.7.0 starts the [forward C ABI contract](compatibility.md#forward-native-c-abi-contract).
Version 1.6.0 and prereleases remain preview. No earlier binary guarantee is implied.
The library is `libterminal_engine_interop.so.1`. The released SDK includes local, remote, device and directory clients.
The [C header](../crates/c/terminal-engine-interop.h) preserves direct ABI 1.1 functions and layouts for local PTYs.
Python, JavaScript/TypeScript and Go use the `te_sdk_*` extension in the same library.
Generated language APIs remain preview. Their unchanged clients can use compatible stable family 1 libraries.
The engine package version and C ABI version are independent.

### Install the C SDK

Download `terminal-engine-c-VERSION-x86_64-unknown-linux-gnu-directory.tar.gz` and `SHA256SUMS` from the [same release](https://github.com/reyamira/terminal-engine/releases/latest).
Installation needs no source checkout, Rust, Zig or Python.

```sh
sha256sum --check --ignore-missing SHA256SUMS
mkdir terminal-engine-sdk
tar -xzf terminal-engine-c-*-directory.tar.gz --strip-components=1 -C terminal-engine-sdk
sdk="$PWD/terminal-engine-sdk"
```

The archive includes headers, the shared library, pkg-config metadata, examples and license notices.
To compile and run the bundled example, install a C compiler and `pkg-config`.
The example starts local PTYs under your account and requires `/bin/sh` and `stty`.

```sh
export PKG_CONFIG_PATH="$sdk/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
cc -std=c11 -pthread "$sdk/examples/c-proof.c" "$sdk/examples/scenario.c" \
  $(pkg-config --cflags --libs terminal-engine) -Wl,-rpath,"$sdk/lib" -o native-client
./native-client
```

Rebuild your application's runtime path after you move the SDK. Keep the notices with redistributed libraries.

### Go SDK

Download `terminal-engine-go-VERSION-x86_64-unknown-linux-gnu.tar.gz` and `SHA256SUMS` from the [same release](https://github.com/reyamira/terminal-engine/releases/latest).
Verify the archive with `sha256sum --check --ignore-missing SHA256SUMS`.
From a consumer directory, set `archive` to its absolute path:

```sh
mkdir -p sdk
tar -xzf "$archive" -C sdk
go mod init example.com/consumer
go mod edit -require=github.com/reyamira/terminal-engine/sdk/go@v0.0.0
go mod edit -replace=github.com/reyamira/terminal-engine/sdk/go="$PWD/sdk/terminal-engine-go"
CGO_ENABLED=1 go build -o app .
LD_LIBRARY_PATH="$PWD/sdk/terminal-engine-go/lib" ./app
```

Use an existing module instead of `go mod init` if the application already has one.
Import `github.com/reyamira/terminal-engine/sdk/go`. Go 1.23 or newer and a C compiler are required.
In Go, `Close` prevents new work without waiting for active calls. You can still cancel or shut down an active operation.
Close owned handles after use.

### Build the Node and Go packages

For a source build, use a trusted full SDK on x86-64 Linux with glibc. Run these commands from the checkout:

```sh
archive=$(bash crates/c/package.sh --directory)
sdk=$(mktemp -d)
tar -xzf "$archive" --strip-components=1 -C "$sdk"
bash crates/bindings/typescript/package.sh --bundle "$sdk" "$(mktemp -d)"
python3 crates/bindings/go/package.py "$sdk" "$(mktemp -d)"
```

Neither package step compiles the engine again. Go packaging uses Python 3.11+ and `gofmt`.

The Node bridge queues up to 4,096 events or 8 MiB per session.
If JavaScript falls behind, `EventListener.on_overflow` reports the missing sequence range, event count and output bytes.
Without that handler, Node emits `TERMINAL_ENGINE_EVENT_OVERFLOW`. Exit and drain notifications remain available.
Events emitted before a native call returns reach JavaScript before that call's promise settles, including shutdown.
See [bounded event capture](node.md#bounded-event-capture) before retaining raw output.

### Build an archive

Build from a checkout with the [native build inputs](development.md#build-and-examples), a C11 compiler, GNU binutils and Python 3.11+.
The proof also requires `pkg-config`, `/proc`, `/bin/sh`, `/bin/cat`, `stty`, `dd` and `od`.
By default the library includes local sessions. Add `--remote`, `--device` or `--directory` to `package.sh` for the corresponding client APIs.

```sh
archive=$(bash crates/c/package.sh)
bash crates/c/run-proof.sh --archive "$archive"
```

The proof runs both the direct and extended C clients on this host, not other platforms.
Use trusted archives only. Review `notices/REDISTRIBUTION.txt` before distribution.
Inspect `BUILD.json` for the source commit, library hash and glibc requirement before installation.
The archive build rejects glibc requirements above 2.39.

For lifecycle checks, extract the SDK into an empty directory and set `sdk` to its absolute path:

```sh
bash crates/c/stress.sh "$sdk" 10000
TE_STRESS_SANITIZE=1 bash crates/c/stress.sh "$sdk" 32
bash crates/c/decoder/run.sh --library "$sdk/lib/libterminal_engine_interop.so.1" --sanitize --rounds 32
```

The sanitizer build instruments the C client. It does not instrument Rust or Zig code in a prebuilt library.

### Generate a Python client from the same library

From the checkout, extract the archive and use its library without rebuilding it:

```sh
sdk=$(mktemp -d)
tar -xzf "$archive" --strip-components=1 -C "$sdk"
bash crates/bindings/generate-bindings.sh \
  --library "$sdk/lib/libterminal_engine_interop.so.1" python
```

Generation uses the Python 3.11+ standard library. The generator loads the library to discover its features.
Use a trusted library built for this host. Keep each new module with its library and expected schema.
An unchanged stable client can use a newer compatible family 1 library after schema validation.
Without `--library`, the generator builds the library first. For example, use `bash crates/bindings/generate-bindings.sh --remote python`.

### Direct local PTY interface

From the extracted SDK root, compile and run a client without Rust or the engine checkout:

```sh
cd "$sdk"
export PKG_CONFIG_PATH="$PWD/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
cc -std=c11 -pthread examples/c-proof.c examples/scenario.c \
  $(pkg-config --cflags --libs terminal-engine) -o client
LD_LIBRARY_PATH="$PWD/lib" ./client
python3 examples/python-proof.py "$PWD/lib/libterminal_engine_interop.so.1"
```

Before opening a session, check `te_interop_abi_compatible(te_interop_abi_version())`.
ABI 1.1 requires the same major version and a library minor version of at least 1.
Treat every nonzero status as failure. Free returned text and error buffers with `te_interop_buffer_free`, not `free`.
An input receipt records admission, not child processing. A successful exit wait includes the final output.
To interrupt a wait without closing the session, use `te_interop_wait_text_start` or `te_interop_wait_exit_start`.
Call `te_interop_wait_result` once on a worker thread. Another thread can call `te_interop_wait_cancel`.
If completion wins the race, the original result stands. Otherwise the worker receives `TE_INTEROP_CANCELLED`.
After all calls return, release the handle with `te_interop_wait_free`, even for a cancelled wait.
`te_interop_shutdown` stops and joins the session owner. It does not free handles.
After all session calls return, call `te_interop_session_free` once.

### Extended interface

Before calling the extension, require `te_sdk_abi_compatible(te_interop_abi_version())`. The minimum is ABI 1.2.
Older preview libraries with experimental extension symbols do not meet this requirement.
If you load a replacement library dynamically, resolve the required `te_sdk_*` symbols before calling them.
Pass your expected UTF-8 JSON schema to `te_sdk_validate` to check that the runtime supports your methods and layouts.
Free the diagnostic buffer with `te_interop_buffer_free` on every status.
Use `te_sdk_schema` to read the library's UTF-8 JSON schema before selecting a method.
The [source schema](../crates/c/schema.json) lists all variants; the library reports only its compiled features.
These include local controllers, observers and documents, plus optional remote, device and directory clients.

Call `te_sdk_call` with a method name such as `Session.spawn` and binary arguments in schema order.
Follow the header's encoding rules. For instance methods, encode the receiver first.
On `TE_INTEROP_ENGINE_ERROR`, decode the method's typed error. Other failures return UTF-8 diagnostics.
`TE_INTEROP_PANIC` includes result encoding failures. The operation may have completed. Do not resend input on that basis.
Free each schema or call output exactly once with `te_interop_buffer_free`, including error results.

Object handles are process-local integers, not direct-interface pointers. Keep them alive through every call that borrows them.
Use `Session.shutdown` to stop and join the owner. Call `te_sdk_release` once per returned handle, including handles inside records.
Do not unload the library while calls, handles or callbacks remain active.

When spawning with a listener, keep its context valid until the final callback with a null event, even if spawn fails.
Copy any needed event data before returning. Do not block, re-enter the owner or let exceptions cross the C boundary.

Available methods do not grant permission. The application still decides whether to paste, open links or access the clipboard.
Remote writes require host permission and writer ownership. Device access also requires application approval.
Use the [operation clients](#typed-operations-and-typescript) for sessions managed through Opcon.

## Generated Python

Run `bash crates/bindings/generate-bindings.sh --remote python` for a [Python client](python.md) with remote support.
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
before any other JSON conversion. Keep this file beside the generated clients.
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

Run `bash crates/bindings/run-language-proof.sh python --remote` for the local PTY, document and direct remote semantic contracts.
The script generates the module, sets its temporary `PYTHONPATH`, and starts a private local host without discovery or relays.
For CLI, socket, MCP and remote TypeScript bindings, use `tsc` and Node.js 22 or later:

```sh
cargo build --release --locked --target-dir target/packaging -p terminal-engine-operations --features remote
bash crates/operations/run-typescript-proof.sh target/packaging/release/terminal-engine-operations
```

The TypeScript proof compiles the generated types and runs a real local PTY client.
