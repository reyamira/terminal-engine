// Run after build.sh: node crates/wasm/checks/webgpu.mjs [--software]
// Needs Chrome or Chromium (CHROMIUM=/path). Uses the real GPU, or SwiftShader with --software.
// BROWSER_EVIDENCE_DIR retains screenshots.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createServer } from 'node:http';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { extname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../example/', import.meta.url));
const types = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.wasm': 'application/wasm' };
const server = createServer(async (request, response) => {
  const { pathname } = new URL(request.url, 'http://localhost');
  if (pathname === '/blank.html') return response.writeHead(200, { 'content-type': 'text/html' }).end('<!doctype html><title>check</title>');
  try {
    if (pathname.includes('..')) throw new Error('path');
    const body = await readFile(join(root, pathname));
    response.writeHead(200, { 'content-type': types[extname(pathname)] ?? 'application/octet-stream' }).end(body);
  } catch { response.writeHead(404).end(); }
});
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const origin = `http://127.0.0.1:${server.address().port}`;

async function launch(flags) {
  const profile = await mkdtemp(join(tmpdir(), 'terminal-engine-webgpu-'));
  const browser = spawn(process.env.CHROMIUM || '/usr/bin/google-chrome-stable', ['--headless=new', '--no-first-run',
    `--user-data-dir=${profile}`, '--remote-debugging-port=0', '--window-size=1000,700', ...flags, 'about:blank'], { stdio: ['ignore', 'ignore', 'pipe'] });
  const endpoint = await new Promise((resolve, reject) => {
    let output = '';
    browser.stderr.on('data', data => { output += data; const match = output.match(/ws:\/\/\S+/); if (match) resolve(match[0]); });
    browser.once('exit', code => reject(new Error(`Chrome exited ${code}: ${output}`)));
  });
  const [page] = (await (await fetch(`http://${new URL(endpoint).host}/json`)).json()).filter(target => target.type === 'page');
  const socket = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise(resolve => { socket.onopen = resolve; });
  const pending = new Map();
  const waiting = [];
  const errors = [];
  let next = 0;
  socket.onmessage = ({ data }) => {
    const message = JSON.parse(data);
    if (message.id) { pending.get(message.id)(message); pending.delete(message.id); return; }
    if (message.method === 'Runtime.exceptionThrown') errors.push(message.params.exceptionDetails.exception?.description);
    if (message.method === 'Runtime.consoleAPICalled' && message.params.type === 'error') errors.push(message.params.args.map(a => a.value ?? a.description).join(' '));
    if (message.method === 'Log.entryAdded' && message.params.entry.level === 'error' && /WebGPU|WGSL|GPU/.test(message.params.entry.text)) errors.push(message.params.entry.text);
    const index = waiting.findIndex(item => item.method === message.method);
    if (index >= 0) waiting.splice(index, 1)[0].resolve();
  };
  const send = (method, params = {}) => new Promise((resolve, reject) => {
    pending.set(++next, message => message.error ? reject(new Error(`${method}: ${message.error.message}`)) : resolve(message.result));
    socket.send(JSON.stringify({ id: next, method, params }));
  });
  for (const domain of ['Page', 'Runtime', 'Log']) await send(`${domain}.enable`);
  return {
    errors, send,
    async open(path) {
      const loaded = new Promise(resolve => waiting.push({ method: 'Page.loadEventFired', resolve }));
      await send('Page.navigate', { url: origin + path });
      await loaded;
    },
    async run(script, ...args) {
      const { result, exceptionDetails } = await send('Runtime.evaluate', { awaitPromise: true, returnByValue: true,
        expression: `(${script})(${args.map(value => JSON.stringify(value)).join(',')})` });
      if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
      return result.value;
    },
    async screenshot(name) {
      if (!process.env.BROWSER_EVIDENCE_DIR) return;
      const { data } = await send('Page.captureScreenshot', { format: 'png' });
      await writeFile(join(process.env.BROWSER_EVIDENCE_DIR, `${name}.png`), Buffer.from(data, 'base64'));
    },
    async close() {
      socket.close();
      const exited = new Promise(resolve => browser.once('exit', resolve));
      browser.kill();
      await exited;
      await rm(profile, { recursive: true, force: true, maxRetries: 5 });
    },
  };
}

// Runs in the page against the public modules.
async function checkSurface() {
  const assert = (value, message) => { if (!value) throw new Error(message); };
  const wasm = await import('/pkg/terminal_engine_wasm.js');
  await wasm.default();
  const { createWebGpuSurface, PAINT_FORMAT } = await import('/webgpu.js');
  const adapter = await navigator.gpu.requestAdapter();
  const device = await adapter.requestDevice();
  const gpuErrors = [];
  device.addEventListener('uncapturederror', event => gpuErrors.push(event.error.message));
  const encoder = new TextEncoder();
  const terminal = wasm.LiveTerminal.withOptions(40, 10, { imageBytes: 1 << 20, scrollbackLines: 100 });
  const canvas = document.createElement('canvas');
  document.body.append(canvas);
  const calls = [];
  let paint = null;
  const solid = (target, color) => {
    const module = target.createShaderModule({ code: `@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
      return vec4f(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0); }
      @fragment fn fs() -> @location(0) vec4f { return vec4f(${color}); }` });
    return target.createRenderPipeline({ layout: 'auto', vertex: { module }, fragment: { module, targets: [{ format: PAINT_FORMAT }] } });
  };
  const layer = name => scene => {
    calls.push(name);
    if (paint?.name !== name) return;
    const pass = scene.encoder.beginRenderPass({ colorAttachments: [{ view: scene.view, loadOp: 'load', storeOp: 'store' }] });
    const { originX, originY, cellWidth, cellHeight } = scene.geometry;
    pass.setScissorRect(originX + 30 * cellWidth, originY + 5 * cellHeight, 4 * cellWidth, cellHeight);
    pass.setPipeline(paint.pipeline);
    pass.draw(3);
    pass.end();
  };
  const lost = [];
  const options = { canvas, terminal, device, padding: 6, font: { family: 'monospace', size: 16 },
    theme: { cursor: 0xff00ff }, below: layer('below'), above: layer('above'), onDeviceLost: info => lost.push(info) };
  const surface = await createWebGpuSurface(options);
  surface.focused = true;
  const grid = surface.fit(500, 260, 1);
  terminal.resize(grid.columns, grid.rows);
  const feed = text => terminal.feed(encoder.encode(text));
  let pixels;
  // The canvas is readable only in the task that drew it.
  const draw = () => {
    const drawn = surface.render({ time: 1 });
    if (drawn) {
      const copy = new OffscreenCanvas(canvas.width, canvas.height).getContext('2d');
      copy.drawImage(canvas, 0, 0);
      pixels = copy.getImageData(0, 0, canvas.width, canvas.height);
    }
    return drawn;
  };
  const cell = (column, row, span = 1) => {
    const { originX, originY, cellWidth, cellHeight } = surface.geometry;
    const found = [];
    for (let y = 0; y < cellHeight; y++) for (let x = 0; x < cellWidth * span; x++) {
      const at = ((originY + row * cellHeight + y) * canvas.width + originX + column * cellWidth + x) * 4;
      found.push([...pixels.data.subarray(at, at + 3)]);
    }
    return found;
  };
  const near = (a, b, tolerance = 2) => a.every((value, index) => Math.abs(value - b[index]) <= tolerance);
  const all = (found, color, tolerance) => found.every(pixel => near(pixel, color, tolerance));
  const share = (found, test) => found.filter(test).length / found.length;

  feed('\x1b[?25l\x1b]11;#102030\x07\x1b]10;#e0e0e0\x07\x1b[2J');
  assert(draw(), 'first render draws');
  assert(!surface.render(), 'an unchanged terminal does not draw');
  await device.queue.onSubmittedWorkDone();
  assert(gpuErrors.length === 0, `GPU validation: ${gpuErrors.join('\n')}`);
  assert(near([...pixels.data.subarray(0, 3)], [16, 32, 48]), `padding uses the background: ${pixels.data.subarray(0, 4)}`);
  assert(all(cell(5, 5), [16, 32, 48]), 'empty cells use the background');

  feed('\x1b[1;1H\x1b[48;2;200;30;40m \x1b[0m\x1b[7m \x1b[0m\x1b[38;2;0;255;0m█\x1b[0mA\x1b[1;6H日\x1b[1;9H👩‍🚀');
  draw();
  assert(all(cell(0, 0), [200, 30, 40]), `exact cell background: ${cell(0, 0)[0]}`);
  assert(all(cell(1, 0), [224, 224, 224]), 'inverse');
  assert(all(cell(2, 0), [0, 255, 0]), 'blocks fill the whole cell');
  const inked = pixel => !near(pixel, [16, 32, 48], 24);
  const ink = { latin: share(cell(3, 0), inked), wideLeft: share(cell(5, 0), inked), wideRight: share(cell(6, 0), inked), gap: share(cell(7, 0), inked) };
  assert(ink.latin > 0.05 && ink.wideLeft > 0.05 && ink.wideRight > 0.05 && ink.gap === 0, `glyph placement: ${JSON.stringify(ink)}`);
  const colorful = share(cell(8, 0, 2), ([r, g, b]) => Math.max(r, g, b) - Math.min(r, g, b) > 70);

  feed('\x1b[3;1H\x1b[4;58;2;255;0;0;9mxx\x1b[0m\x1b[3;5H\x1b[?25h');
  draw();
  assert(cell(0, 2).some(pixel => near(pixel, [255, 0, 0])) && cell(0, 2).some(pixel => near(pixel, [224, 224, 224], 6)), 'underline color is separate from strikethrough');
  assert(all(cell(4, 2), [255, 0, 255]), 'block cursor');
  feed('\x1b[2;3H');
  assert(draw(), 'a cursor move draws');
  assert(all(cell(4, 2), [16, 32, 48]) && all(cell(2, 1), [255, 0, 255]), 'the cursor leaves no trail');
  surface.focused = false;
  draw();
  assert(share(cell(2, 1), pixel => near(pixel, [16, 32, 48])) > 0.5 && cell(2, 1).some(pixel => near(pixel, [255, 0, 255])), 'an unfocused cursor is hollow');
  surface.focused = true;
  feed('\x1b[1;6H');
  draw();
  assert(cell(6, 0).some(pixel => near(pixel, [255, 0, 255])), 'the cursor covers a wide character');
  feed('\x1b[?25l');

  const { cellWidth, cellHeight } = surface.geometry;
  const rgba = btoa(String.fromCharCode(255, 0, 0, 255, 0, 0, 255, 255));
  feed(`\x1b[5;11H\x1b_Ga=T,f=32,s=2,v=1,i=3,c=4,r=2,q=2;${rgba}\x1b\\\x1b[5;21H\x1b_Ga=T,f=32,s=2,v=1,x=1,w=1,i=4,c=2,r=1,z=-1,q=2;${rgba}\x1b\\\x1b[5;21H█`);
  draw();
  assert(all(cell(10, 4), [255, 0, 0], 3) && all(cell(13, 5), [0, 0, 255], 3), `image colors: ${cell(10, 4)[0]} ${cell(13, 5)[0]}`);
  assert(all(cell(21, 4), [0, 0, 255], 3), 'a crop samples only its own pixels');
  assert(all(cell(20, 4), [224, 224, 224]), 'text covers an image below it');
  feed('\x1b_Ga=d,d=I,i=3,q=2\x1b\\');
  draw();
  assert(all(cell(10, 4), [16, 32, 48]), 'a deleted image disappears');

  feed('\x1b[6;31H\x1b[48;2;9;99;9m \x1b[0m');
  paint = { name: 'below', pipeline: solid(device, '1.0, 1.0, 1.0, 1.0') };
  calls.length = 0;
  draw();
  assert(calls.join() === 'below,above', `composition order: ${calls}`);
  assert(all(cell(30, 5), [9, 99, 9]) && all(cell(31, 5), [255, 255, 255]), 'application graphics below the cells');
  paint.name = 'above';
  assert(!surface.render(), 'application changes need invalidate');
  surface.invalidate();
  draw();
  assert(all(cell(30, 5), [255, 255, 255]), 'application graphics above the cells');
  paint = null;

  const invert = 'fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32> { return vec4<f32>(color.a - color.rgb, color.a); }';
  await surface.setEffects([invert]);
  draw();
  assert(all(cell(0, 0), [55, 225, 215]), `one effect: ${cell(0, 0)[0]}`);
  for (const [count, expected] of [[2, [200, 30, 40]], [3, [55, 225, 215]], [4, [200, 30, 40]]]) {
    await surface.setEffects(Array(count).fill(invert));
    draw();
    assert(all(cell(0, 0), expected), `${count} effects: ${cell(0, 0)[0]}`);
  }
  let rejected = false;
  await surface.setEffects(['fn postprocess( broken']).catch(() => { rejected = true; });
  surface.invalidate();
  draw();
  assert(rejected && all(cell(0, 0), [200, 30, 40]), 'invalid WGSL keeps the previous effects');
  await surface.setEffects([`fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32> {
    let grid = vec2<u32>(effect.viewport_size / effect.cell_size + 0.5);
    let ok = all(grid == effect.grid_size) && effect.viewport_origin.x == 6.0 && effect.focused == 1u && effect.time_seconds == 1.0
      && all(effect.resolution == vec2<f32>(textureDimensions(input_texture)));
    return select(vec4<f32>(1.0, 0.0, 0.0, 1.0), vec4<f32>(0.0, 1.0, 0.0, 1.0), ok); }`]);
  draw();
  assert(all(cell(0, 0), [0, 255, 0]), 'effect uniforms describe the grid');
  await surface.setEffects([]);

  terminal.select(0, 0, 1, 0, false);
  draw();
  assert(all(cell(0, 0), [0x36, 0x4f, 0x73]), 'selection highlight');
  terminal.clearSelection();

  const smaller = surface.fit(300, 150, 2);
  terminal.resize(smaller.columns, smaller.rows);
  feed('\x1b[H\x1b[2J\x1b[48;2;1;2;200m \x1b[0m');
  draw();
  assert(canvas.width === 600 && surface.geometry.cellHeight > cellHeight * 1.7, 'high density uses more pixels');
  assert(all(cell(0, 0), [1, 2, 200]), 'drawing after a resize');
  const box = canvas.getBoundingClientRect();
  const css = surface.cellBox(3, 2);
  const hit = surface.cellAt(box.left + css.left + css.width / 2, box.top + css.top + css.height / 2);
  assert(hit.column === 3 && hit.row === 2, 'pointer mapping matches cell boxes');

  // Exceed the first atlas size with distinct wide glyphs and styles.
  const large = surface.fit(1000, 640, 2);
  terminal.resize(large.columns, large.rows);
  let code = 0x4e00;
  for (let page = 0; page < 12; page++) {
    let text = `\x1b[H\x1b[${page % 2 ? '1' : '22'}m`;
    for (let count = 0; count < Math.floor(large.columns / 2) * (large.rows - 1); count++) text += String.fromCodePoint(code++);
    feed(`${text}\x1b[0m`);
    draw();
  }
  assert(cell(0, 0, 2).some(pixel => !near(pixel, [16, 32, 48], 24)), 'text survives atlas resets');

  // An application-owned device: the application recovers it.
  feed('\x1b[H\x1b[2J\x1b[48;2;7;8;9m \x1b[0m');
  draw();
  device.destroy();
  await device.lost;
  await new Promise(resolve => setTimeout(resolve));
  assert(lost.length === 1 && lost[0].recovering === false && !surface.ready, 'loss is reported to the device owner');
  feed('missed while lost');
  assert(surface.render() === false, 'rendering while lost is a no-op');
  const replacement = await (await navigator.gpu.requestAdapter()).requestDevice();
  replacement.addEventListener('uncapturederror', event => gpuErrors.push(event.error.message));
  await surface.recover(replacement);
  draw();
  assert(surface.ready && all(cell(0, 0), [7, 8, 9]) && cell(1, 0).some(pixel => !near(pixel, [16, 32, 48], 24)), 'recovery redraws current contents');
  surface.dispose();
  let open = true;
  replacement.lost.then(() => { open = false; });
  await replacement.queue.onSubmittedWorkDone();
  assert(open, 'dispose keeps the application device');

  // A device owned by the surface recovers without the application.
  const second = document.createElement('canvas');
  document.body.append(second);
  let devices = 0;
  const recovered = Promise.withResolvers();
  const owned = await createWebGpuSurface({ canvas: second, terminal, onDevice: () => { if (++devices === 2) recovered.resolve(); } });
  owned.render();
  owned.device.destroy();
  await recovered.promise;
  assert(owned.render(), 'an owned device recovers and redraws');
  owned.dispose();
  terminal.free();
  assert(gpuErrors.length === 0, `GPU validation: ${gpuErrors.join('\n')}`);
  const { vendor, architecture, isFallbackAdapter } = adapter.info;
  return { adapter: [vendor, architecture, isFallbackAdapter ? 'software' : 'hardware'].join(' '), colorfulEmojiShare: colorful, ink };
}

async function measure() {
  const wasm = await import('/pkg/terminal_engine_wasm.js');
  const { createWebGpuSurface } = await import('/webgpu.js');
  const terminal = wasm.LiveTerminal.withOptions(80, 24, { scrollbackLines: 5000 });
  const canvas = document.createElement('canvas');
  document.body.append(canvas);
  const surface = await createWebGpuSurface({ canvas, terminal });
  const grid = surface.fit(1600, 900, 1);
  terminal.resize(grid.columns, grid.rows);
  const encoder = new TextEncoder();
  const time = async (count, step) => {
    for (let i = 0; i < 20; i++) { step(i); surface.render(); }
    await surface.device.queue.onSubmittedWorkDone();
    const start = performance.now();
    for (let i = 0; i < count; i++) { step(i); surface.render(); }
    return Number(((performance.now() - start) / count).toFixed(3));
  };
  const line = 'The quick brown fox 0123456789 '.repeat(8).slice(0, grid.columns);
  const report = { grid: `${grid.columns}x${grid.rows}`,
    cursorMoveMs: await time(300, i => terminal.feed(encoder.encode(`\x1b[${1 + i % grid.rows};5H`))),
    oneRowMs: await time(300, i => terminal.feed(encoder.encode(`\x1b[5;1H${i}`))),
    scrollingMs: await time(300, i => terminal.feed(encoder.encode(`${line}${i}\r\n`))) };
  surface.dispose();
  terminal.free();
  return report;
}

async function checkDemo(browser) {
  await browser.open('/local.html');
  const settle = () => browser.run('() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))');
  await browser.run(`async () => { while (!window.terminalDemo) await new Promise(resolve => setTimeout(resolve, 20)); }`);
  await settle();
  const text = () => browser.run(`() => [...document.querySelector('.terminal-text-mirror').children].map(row => row.textContent.trimEnd()).join('\\n').trimEnd()`);
  const type = async value => { await browser.send('Input.insertText', { text: value }); await settle(); };
  const key = async (name, code, modifiers = 0, extra = {}) => {
    const event = { key: name, windowsVirtualKeyCode: code, modifiers, ...extra };
    await browser.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', ...event });
    await browser.send('Input.dispatchKeyEvent', { type: 'keyUp', ...event });
    await settle();
  };
  const command = async value => { await type(value); await key('Enter', 13); await settle(); };
  const mouse = (type, x, y, extra = {}) => browser.send('Input.dispatchMouseEvent', { type, x, y, button: 'left', clickCount: 1, ...extra });
  const place = (column, row) => browser.run(`(column, row) => { const box = document.querySelector('[data-terminal-grid]').getBoundingClientRect();
    const cell = terminalDemo.surface.cellBox(column, row); return [box.left + cell.left + cell.width / 2, box.top + cell.top + cell.height / 2]; }`, column, row);
  return { settle, text, type, key, command, mouse, place };
}

const software = process.argv.includes('--software');
const flags = software ? ['--enable-unsafe-webgpu', '--use-webgpu-adapter=swiftshader', '--enable-unsafe-swiftshader', '--ignore-gpu-blocklist',
  '--enable-features=Vulkan', '--use-vulkan=swiftshader', '--use-angle=swiftshader']
  : ['--enable-unsafe-webgpu', '--enable-features=Vulkan', '--use-angle=vulkan'];
let browser;
try {
  browser = await launch(flags);
  await browser.open('/blank.html');
  console.log('Surface', await browser.run(checkSurface.toString()));
  if (!software) console.log('CPU milliseconds per frame', await browser.run(measure.toString()));

  const { settle, text, type, key, command, mouse, place } = await checkDemo(browser);
  assert.equal(await browser.run(`() => document.querySelector('#status').textContent`), 'WebGPU');
  assert.match(await text(), /日本語も表示できます/, 'readable text mirrors the canvas');
  await command('echo こんにちは');
  assert.match(await text(), /\nこんにちは\n\$$/);

  // IME: the composition is visible at the cursor and only the commit is sent.
  await browser.send('Input.imeSetComposition', { text: 'にほん', selectionStart: 3, selectionEnd: 3 });
  await settle();
  const composing = await browser.run(`() => { const input = document.querySelector('.terminal-local-input'); const box = input.getBoundingClientRect();
    return { value: input.value, clip: getComputedStyle(input).clipPath, left: box.left, top: box.top, height: box.height }; }`);
  const cursor = await browser.run(`() => { let cursor; const data = terminalDemo.terminal; data.updateFrame(0); const h = data.frameHeader(); return [h[10], h[11]]; }`);
  const [cursorX, cursorY] = await place(...cursor);
  assert.equal(composing.value, 'にほん');
  assert.equal(composing.clip, 'none');
  assert(Math.abs(composing.left - cursorX) < 12 && Math.abs(composing.top + composing.height / 2 - cursorY) < 12, `composition sits at the cursor: ${JSON.stringify(composing)} ${cursorX},${cursorY}`);
  assert(!(await text()).includes('にほん'), 'preedit stays private');
  await browser.screenshot('ime');
  await type('日本');
  assert.match(await text(), /\$ 日本$/);
  assert.equal(await browser.run(`() => getComputedStyle(document.querySelector('.terminal-local-input')).clipPath`), 'inset(50%)');
  await key('c', 67, 2);
  assert.match(await text(), /\^C\n\$$/, 'Ctrl+C interrupts without a selection');

  await command('seq 5000');
  const [x, y] = await place(5, 5);
  await browser.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x, y, deltaX: 0, deltaY: -400 });
  await settle();
  const scrolled = await text();
  assert(!scrolled.endsWith('$') && /49\d\d/.test(scrolled), 'the wheel scrolls into history');
  await browser.run('() => { terminalDemo.terminal.scrollToRow(0); terminalDemo.surface.invalidate(); }');
  await settle();
  assert.match(await text(), /Type help for commands/, 'all history is reachable');
  await type('x');
  assert.match(await text(), /5000\n\$ x$/, 'typing returns to the newest output');

  // Drag, copy with Ctrl+C, then double-click.
  await key('c', 67, 2);
  await command('echo copy this 日本 text');
  const rows = (await text()).split('\n');
  const row = rows.lastIndexOf('copy this 日本 text');
  await browser.send('Browser.grantPermissions', { origin, permissions: ['clipboardReadWrite', 'clipboardSanitizedWrite'] });
  const copied = () => browser.run('() => navigator.clipboard.readText()');
  const [fromX, atY] = await place(5, row);
  const [toX] = await place(13, row);
  await mouse('mousePressed', fromX, atY, { buttons: 1 });
  await mouse('mouseMoved', toX, atY, { buttons: 1 });
  await mouse('mouseReleased', toX, atY);
  await settle();
  await browser.screenshot('selection');
  await key('c', 67, 2, { commands: ['copy'] });
  assert.equal(await copied(), 'this 日本', 'dragging selects cells and Ctrl+C copies them');
  assert(!(await text()).endsWith('^C\n$'), 'copying does not interrupt');
  await mouse('mousePressed', fromX, atY, { buttons: 1 });
  await mouse('mouseReleased', fromX, atY);
  await mouse('mousePressed', fromX, atY, { buttons: 1, clickCount: 2 });
  await mouse('mouseReleased', fromX, atY, { clickCount: 2 });
  await key('c', 67, 2, { commands: ['copy'] });
  assert.equal(await copied(), 'this', 'double-click selects a word');
  const press = async (clickCount) => { await mouse('mousePressed', fromX, atY, { buttons: 1, clickCount }); await mouse('mouseReleased', fromX, atY, { clickCount }); };
  for (const clicks of [1, 2, 3]) await press(clicks);
  await key('c', 67, 2, { commands: ['copy'] });
  assert.equal(await copied(), 'copy this 日本 text', 'triple-click selects a line');
  // The two rows above hold "$ echo copy ..." and "copy this ...".
  const [boxX, boxY] = await place(8, row - 1);
  await mouse('mousePressed', fromX, atY, { buttons: 1, modifiers: 1 });
  await mouse('mouseMoved', boxX, boxY, { buttons: 1, modifiers: 1 });
  await mouse('mouseReleased', boxX, boxY, { modifiers: 1 });
  await key('c', 67, 2, { commands: ['copy'] });
  assert.equal(await copied(), 'o co\nthis', 'Alt selects a rectangle');

  // Mouse reporting goes to the backend; Shift still selects.
  await browser.run(`() => { const { backend, terminal, surface } = terminalDemo; window.sent = []; window.realSend = backend.send;
    backend.send = data => sent.push(data); terminal.feed(new TextEncoder().encode('\\x1b[?1000h\\x1b[?1006h\\x1b[?1h')); surface.invalidate(); }`);
  await settle();
  await press(1);
  await browser.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: fromX, y: atY, deltaX: 0, deltaY: -25 });
  await key('ArrowUp', 38);
  assert.deepEqual(await browser.run('() => sent'), [`\x1b[<0;6;${row + 1}M`, `\x1b[<0;6;${row + 1}m`, `\x1b[<64;6;${row + 1}M`, '\x1bOA']);
  await mouse('mousePressed', fromX, atY, { buttons: 1, modifiers: 8 });
  await mouse('mouseMoved', toX, atY, { buttons: 1, modifiers: 8 });
  await mouse('mouseReleased', toX, atY, { modifiers: 8 });
  assert.equal(await browser.run('() => terminalDemo.terminal.selectionText()'), 'this 日本', 'Shift selects during mouse reporting');
  await browser.run(`() => { const { backend, terminal, surface } = terminalDemo; backend.send = realSend;
    terminal.clearSelection(); terminal.feed(new TextEncoder().encode('\\x1b[?1000l\\x1b[?1006l\\x1b[?1l')); surface.invalidate(); }`);

  await command('image');
  await browser.run(`async () => { for (let i = 0; i < 100 && terminalDemo.terminal.framePlacements().length === 0; i++) await new Promise(resolve => setTimeout(resolve, 20)); }`);
  await settle();
  await browser.run(`() => { document.querySelector('#graphics').click(); document.querySelector('#effect').click(); }`);
  await browser.run('() => new Promise(resolve => setTimeout(resolve, 200))');
  await browser.screenshot('composition');
  assert.equal(await browser.run('() => document.querySelectorAll("#viewport canvas").length'), 1, 'one visible canvas');

  await command('mail');
  assert.match(await text(), /^Inbox/);
  await browser.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x, y, deltaX: 0, deltaY: 40 });
  await settle();
  const highlighted = () => browser.run(`() => { const { terminal } = terminalDemo; const frame = JSON.parse(terminal.frame());
    return frame.cells.findIndex(cells => cells[1].flags & 16); }`);
  assert.equal(await highlighted(), 3, 'the wheel sends an arrow key to a full-screen program');
  await key('ArrowDown', 40);
  assert.equal(await highlighted(), 4);
  await browser.screenshot('mail');
  await key('q', 81, 0, { text: 'q' });
  assert.match(await text(), /\$ mail\n\$$/, 'leaving the alternate screen restores the shell');

  const before = await browser.run('() => terminalDemo.surface.geometry');
  await browser.send('Emulation.setDeviceMetricsOverride', { width: 700, height: 500, deviceScaleFactor: 2, mobile: false });
  await settle();
  await settle();
  const after = await browser.run(`() => ({ ...terminalDemo.surface.geometry, css: document.querySelector('#viewport').clientWidth,
    terminal: [Number(document.querySelector('#viewport').dataset.columns), Number(document.querySelector('#viewport').dataset.rows)] })`);
  assert(after.columns < before.columns && after.cellHeight > before.cellHeight * 1.7, `resize and density: ${JSON.stringify(after)}`);
  assert.deepEqual(after.terminal, [after.columns, after.rows]);
  assert.equal(after.width, after.css * 2);
  await browser.screenshot('resized');
  await key('Tab', 9, 8);
  assert.notEqual(await browser.run('() => document.activeElement.className'), 'terminal-local-input', 'Shift+Tab leaves the terminal');
  await browser.run('() => { terminalDemo.session.dispose(); terminalDemo.surface.dispose(); }');
  assert.deepEqual(browser.errors, []);
  await browser.close();

  // Without a GPU the same mount shows plain text.
  browser = await launch(['--disable-gpu', '--disable-features=WebGPU,WebGPUService']);
  const fallback = await checkDemo(browser);
  assert.match(await browser.run(`() => document.querySelector('#status').textContent`), /^Text only: /);
  await fallback.command('echo まだ動く');
  assert.match(await browser.run(`() => document.querySelector('[data-terminal-grid]').innerText`), /まだ動く/, 'the fallback is visible and interactive');
  await browser.screenshot('fallback');
  assert.deepEqual(browser.errors, []);
  console.log('Browser WebGPU checks passed');
} finally {
  await browser?.close();
  server.close();
}
