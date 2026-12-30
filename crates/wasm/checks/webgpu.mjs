// Run after build.sh: node crates/wasm/checks/webgpu.mjs [--software | --firefox] [--contract]
// Needs font files from subset-fonts.py in example/fonts: latin.ttf, latin-bold.ttf and japanese.otf.
// Needs Chrome or Chromium (CHROMIUM=/path). Uses the real GPU, or SwiftShader with --software.
// BROWSER_EVIDENCE_DIR retains screenshots.
import assert from 'node:assert/strict';
import { launch, launchFirefox, origin, requested, server } from './page.mjs';
import { checkCoverageContract } from './webgpu-coverage-contract.mjs';
import { checkHostContract } from './webgpu-host-contract.mjs';
import { checkSurfaceMemory } from './webgpu-surface-memory.mjs';

// Runs in the page against the public modules.
async function checkSurface() {
  const assert = (value, message) => { if (!value) throw new Error(message); };
  const rejects = async (promise, pattern, message) => { let error; await promise.catch(e => { error = e; });
    assert(error && pattern.test(`${error.name} ${error.code ?? ''} ${error.message}`), `${message}: ${error}`); };
  let submissions = 0;
  const { submit } = GPUQueue.prototype;
  GPUQueue.prototype.submit = function (...args) { submissions++; return submit.apply(this, args); };
  const { createWebGpuSurface, createWebGpuTerminal, JAPANESE_RANGES, PAINT_FORMAT } = await import('/webgpu.js');
  const gpuErrors = [];
  const encoder = new TextEncoder();
  const terminal = await createWebGpuTerminal(40, 10, { imageBytes: 1 << 20, scrollbackLines: 100 });
  const holder = document.createElement('div');
  Object.assign(holder.style, { width: '500px', height: '260px' });
  const canvas = document.createElement('canvas');
  holder.append(canvas);
  document.body.append(holder);
  const pipelines = {};
  let devices = 0;
  const onDevice = device => {
    devices++;
    device.addEventListener('uncapturederror', event => gpuErrors.push(event.error.message));
    const module = device.createShaderModule({ code: `@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
      return vec4f(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0); }
      @fragment fn red() -> @location(0) vec4f { return vec4f(1.0, 0.0, 0.0, 1.0); }
      @fragment fn half_blue() -> @location(0) vec4f { return vec4f(0.0, 0.0, 0.5, 0.5); }` });
    for (const entryPoint of ['red', 'half_blue']) {
      pipelines[entryPoint] = device.createRenderPipeline({ layout: 'auto', vertex: { module }, fragment: { module, entryPoint, targets: [{ format: PAINT_FORMAT }] } });
    }
  };
  const calls = [];
  const areas = { below: null, above: null };
  const layer = (name, pipeline) => scene => {
    calls.push(name);
    if (!areas[name]) return;
    const { originX, originY, cellWidth, cellHeight } = scene.geometry;
    const [column, row, columns, rows] = areas[name];
    const pass = scene.encoder.beginRenderPass({ colorAttachments: [{ view: scene.view, loadOp: 'load', storeOp: 'store' }] });
    pass.setScissorRect(originX + column * cellWidth, originY + row * cellHeight, columns * cellWidth, rows * cellHeight);
    pass.setPipeline(pipelines[pipeline]);
    pass.draw(3);
    pass.end();
  };
  const lost = [];
  const errors = [];
  let japaneseLoads = 0;
  const latin = await (await fetch('/fonts/latin.ttf')).arrayBuffer();
  const fonts = [latin, '/fonts/latin-bold.ttf', { source: () => { japaneseLoads++; return '/fonts/japanese.otf'; }, ranges: JAPANESE_RANGES }];
  const options = { canvas, terminal, fonts, padding: 6, below: layer('below', 'red'), above: layer('above', 'half_blue'),
    onDevice, onDeviceLost: info => lost.push(info), onError: error => errors.push(error) };

  const spare = () => ({ ...options, canvas: document.createElement('canvas') });
  await rejects(createWebGpuSurface({ ...spare(), fonts: [] }), /at least one font/, 'fonts are required');
  await rejects(createWebGpuSurface({ ...spare(), fonts: [encoder.encode('wOF2 not supported')] }), /WOFF2/, 'WOFF2 is explained');
  await rejects(createWebGpuSurface({ ...spare(), deviceRequest: { limits: { maxNothing: 1 } } }), /unknown WebGPU limit: maxNothing/, 'unknown limits');
  await rejects(createWebGpuSurface({ ...spare(), deviceRequest: { features: ['nothing'] } }), /unknown WebGPU feature: nothing/, 'unknown features');
  await rejects(createWebGpuSurface({ ...spare(), deviceRequest: { limits: { maxTextureDimension2D: 1 << 30 } } }), /no-device/, 'impossible limits');
  const base = await import('/pkg/terminal_engine_wasm.js');
  await base.default();
  const foreign = new base.LiveTerminal(10, 2);
  await rejects(createWebGpuSurface({ ...spare(), terminal: foreign }), /createWebGpuTerminal/, 'a terminal from the small module');
  foreign.free();

  const adapter = await navigator.gpu.requestAdapter();
  const features = [...adapter.features].filter(name => name === 'float32-filterable');
  const surface = await createWebGpuSurface({ ...options, deviceRequest: { features, limits: { maxTextureDimension2D: adapter.limits.maxTextureDimension2D } } });
  assert(surface.device instanceof GPUDevice && features.every(name => surface.device.features.has(name))
    && surface.device.limits.maxTextureDimension2D === adapter.limits.maxTextureDimension2D, 'requested features and limits reach the shared device');
  surface.focused = true;
  const grid = surface.fit(500, 260, 1);
  terminal.resize(grid.columns, grid.rows);
  const feed = text => terminal.feed(encoder.encode(text));
  let pixels;
  // The canvas is readable only in the task that drew it.
  const draw = (time = 1) => {
    submissions = 0;
    const drawn = surface.render({ time });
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

  // Text, colors, cursor and fonts.
  feed('\x1b[?25l\x1b]11;#102030\x07\x1b]10;#e0e0e0\x07\x1b[2J');
  assert(draw(), 'first render draws');
  assert(calls.join() === 'below,above' && submissions === 2, `one host and one terminal submission: ${submissions}`);
  assert(!surface.render(), 'an unchanged terminal does not draw');
  const { geometry } = surface;
  assert(canvas.width === geometry.width && canvas.height === geometry.height && canvas.width <= 500, 'the canvas covers whole cells');
  assert(near([...pixels.data.subarray(0, 3)], [16, 32, 48]) && all(cell(5, 5), [16, 32, 48]), 'background and padding');
  feed('\x1b[1;1H\x1b[48;2;200;30;40m \x1b[0m\x1b[7m \x1b[0m\x1b[38;2;0;255;0m█\x1b[0mA');
  draw();
  assert(calls.length === 2 && submissions === 1, `terminal output reuses host graphics: ${submissions}`);
  assert(all(cell(0, 0), [200, 30, 40]) && all(cell(1, 0), [224, 224, 224]) && all(cell(2, 0), [0, 255, 0]), 'cell colors');
  const inked = pixel => !near(pixel, [16, 32, 48], 24);
  assert(share(cell(3, 0), inked) > 0.05 && japaneseLoads === 0, 'Latin text needs no Japanese font');
  const invalidated = new Promise(resolve => { surface.onInvalidate = resolve; });
  feed('\x1b[1;6H鬱');
  draw();
  const missing = cell(5, 0, 2);
  await invalidated;
  surface.onInvalidate = null;
  draw();
  assert(japaneseLoads === 1 && !cell(5, 0, 2).every((pixel, at) => near(pixel, missing[at])) && share(cell(5, 0, 2), inked) > 0.15, 'Japanese text loads its font once and redraws');
  feed('\x1b[1;8H龍');
  draw();
  assert(japaneseLoads === 1 && share(cell(7, 0, 2), inked) > 0.1, 'a loaded font is reused');
  // Lines must be unbroken across cells.
  feed('\x1b[3;1H┌──┐\x1b[4;1H│  │\x1b[5;1H├──┤');
  draw();
  const { cellWidth, cellHeight } = geometry;
  const column = [2, 3, 4].flatMap(row => cell(0, row));
  const unbroken = Array.from({ length: cellWidth }, (_, x) => x).some(x => {
    for (let y = Math.ceil(cellHeight / 2) + 1; y < cellHeight * 3; y++) if (!inked(column[y * cellWidth + x])) return false;
    return true;
  });
  assert(unbroken, 'box drawing has no gaps');
  feed('\x1b[7;5H\x1b[?25h\x1b[2 q');
  draw();
  assert(all(cell(4, 6), [224, 224, 224]), 'block cursor');
  surface.focused = false;
  draw();
  assert(share(cell(4, 6), inked) < 0.6 && share(cell(4, 6), inked) > 0.1, 'an unfocused cursor is hollow');
  surface.focused = true;
  feed('\x1b[1 q');
  draw();
  const wait = surface.nextDeadline;
  assert(wait > 0 && wait <= 600, `the cursor schedules its blink: ${wait}`);
  await new Promise(resolve => setTimeout(resolve, wait + 5));
  assert(draw() && all(cell(4, 6), [16, 32, 48]), 'the cursor blinks');
  feed('\x1b[?25l');

  // Images and host graphics, then the same points through an effect.
  const green = btoa(String.fromCharCode(0, 255, 0, 255));
  feed(`\x1b[2J\x1b[6;11H\x1b_Ga=T,f=32,s=1,v=1,i=3,c=4,r=2,q=2;${green}\x1b\\\x1b[6;21H\x1b[48;2;9;99;9m \x1b[0m█`);
  areas.below = [18, 5, 8, 2];
  areas.above = [12, 6, 10, 1];
  assert(!draw() || calls.length === 2, 'host graphics wait for invalidate');
  surface.invalidate();
  draw();
  assert(submissions === 2 && calls.length === 4, 'changed graphics use one more submission');
  // Half blue over a color, blended in linear light.
  const encode = value => Math.round(255 * (value <= 0.0031308 ? 12.92 * value : 1.055 * value ** (1 / 2.4) - 0.055));
  const decode = value => (value /= 255) <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
  const veil = ([r, g, b]) => [encode(decode(r) / 2), encode(decode(g) / 2), encode(decode(b) / 2 + 0.5)];
  const samples = [['host graphics', [19, 5], [255, 0, 0]], ['cell over graphics', [20, 5], [9, 99, 9]], ['text over graphics', [21, 5], [224, 224, 224]],
    ['image', [10, 5], [0, 255, 0]], ['graphics over image', [13, 6], veil([0, 255, 0])], ['both layers', [19, 6], veil([255, 0, 0])],
    ['graphics over background', [16, 6], veil([16, 32, 48])], ['background', [2, 8], [16, 32, 48]]];
  const verify = (label, map = color => color) => {
    for (const [name, at, color] of samples) assert(all(cell(...at), map(color), 3), `${label}, ${name}: ${cell(...at)[0]} is not ${map(color)}`);
  };
  verify('composed');
  // Partial updates must match a complete redraw, including blended rows.
  for (let step = 0; step < 6; step++) { feed(`\x1b[${6 + step % 3};1Hstep ${step}`); draw(); assert(submissions === 1, 'partial updates submit once'); }
  verify('after partial updates');
  const partial = pixels.data.slice();
  surface.invalidate();
  draw();
  assert(pixels.data.every((value, at) => Math.abs(value - partial[at]) <= 1), 'partial and complete redraws match');

  const invert = 'fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32> { return vec4<f32>(color.a - color.rgb, color.a); }';
  const pendingEffect = surface.setEffects([invert]);
  feed('\x1b[1;1Hdrawn while compiling');
  assert(draw(), 'rendering continues while effects compile');
  verify('before the effect is ready');
  assert(await pendingEffect === true, 'effects install');
  draw(2);
  verify('through an effect', color => color.map(value => 255 - value));
  const race = [surface.setEffects([invert, invert]), surface.setEffects([]), surface.setEffects([invert])];
  assert((await Promise.all(race)).join() === 'false,false,true', 'the latest effects win');
  draw(3);
  verify('after overlapping changes', color => color.map(value => 255 - value));
  await rejects(surface.setEffects(['fn postprocess( broken']), /invalid trusted postprocessing/, 'invalid WGSL');
  draw(4);
  verify('after invalid WGSL', color => color.map(value => 255 - value));
  await surface.setEffects([`fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32> {
    let grid = vec2<u32>(effect.viewport_size / effect.cell_size + 0.5);
    let ok = all(grid == effect.grid_size) && effect.viewport_origin.x == 6.0 && effect.focused == 1u && effect.time_seconds == 5.0;
    return select(vec4<f32>(1.0, 0.0, 0.0, 1.0), vec4<f32>(0.0, 1.0, 0.0, 1.0), ok); }`]);
  draw(5);
  assert(all(cell(0, 0), [0, 255, 0]), 'effect uniforms describe the grid');
  await surface.setEffects([]);
  terminal.select(24, 8, 27, 8, false);
  draw();
  assert(share(cell(24, 8), pixel => near(pixel, [0x36, 0x4f, 0x73])) > 0.4, 'selection highlight');
  terminal.clearSelection();

  // Size, density and font changes.
  const callsBefore = calls.length;
  const smaller = surface.fit(300, 200, 2);
  terminal.resize(smaller.columns, smaller.rows);
  areas.below = areas.above = [0, 1, 2, 1];
  feed('\x1b[H\x1b[2J\x1b[48;2;1;2;200m \x1b[0m');
  draw();
  assert(calls.length === callsBefore + 2, 'a resize redraws host graphics');
  assert(canvas.width === surface.geometry.width && surface.geometry.cellHeight > cellHeight * 1.8, 'high density uses more pixels');
  assert(all(cell(0, 0), [1, 2, 200]) && all(cell(0, 1), veil([255, 0, 0]), 3), 'drawing after a resize');
  const box = canvas.getBoundingClientRect();
  const css = surface.cellBox(3, 2);
  const hit = surface.cellAt(box.left + css.left + css.width / 2, box.top + css.top + css.height / 2);
  assert(hit.column === 3 && hit.row === 2 && Math.abs(box.width - canvas.width / 2) < 0.01, 'pointer mapping matches cell boxes');
  const bigger = surface.setFont({ size: 24 });
  terminal.resize(bigger.columns, bigger.rows);
  assert(bigger.columns < smaller.columns && draw(), 'font size changes the grid');

  // Loss: effects, fonts and host pipelines return, including an effect that was compiling.
  await surface.setEffects([invert]);
  draw();
  const old = surface.device;
  const recovered = new Promise(resolve => { surface.onInvalidate = () => { if (surface.ready && surface.device !== old) resolve(); }; });
  const interrupted = surface.setEffects([invert, invert]);
  old.destroy();
  feed('\x1b[H\x1b[2J\x1b[48;2;7;8;9m \x1b[0m鬱');
  surface.render();
  await recovered;
  assert(lost.length === 1 && devices === 2 && surface.device !== old, `one recovery: ${lost.length}, ${devices}`);
  assert(await interrupted === true, 'an interrupted effect compiles again');
  draw(6);
  assert(all(cell(0, 0), [7, 8, 9]) && share(cell(1, 0, 2), inked) > 0.1 && all(cell(0, 1), veil([255, 0, 0]), 3), 'recovery redraws text, fonts, graphics and effects');
  assert(errors.length === 0, `no surface errors: ${errors}`);
  // The other order: recovery finishes before the rejected compilation resumes.
  const nativeTimeout = globalThis.setTimeout;
  let held = 0;
  const second = surface.device;
  const replaced = new Promise(resolve => { surface.onInvalidate = () => { if (surface.ready && surface.device !== second) resolve(); }; });
  globalThis.setTimeout = (callback, delay, ...args) => {
    if (delay !== undefined) return nativeTimeout(callback, delay, ...args);
    held++;
    replaced.then(() => nativeTimeout(callback, 0));
  };
  const late = surface.setEffects([invert]).then(value => ({ value }), error => ({ error }));
  surface.device.destroy();
  const outcome = await late;
  globalThis.setTimeout = nativeTimeout;
  await replaced;
  // Firefox lets the compilation finish; Chrome rejects it.
  assert(held === (navigator.userAgent.includes('Firefox') ? 0 : 1), `the compilation was rejected by the loss: ${held}`);
  assert(outcome.value === true, `an effect survives a recovery that finishes first: ${outcome.error}`);
  draw(7);
  assert(all(cell(0, 0), [248, 247, 246]), `the late effect is installed: ${cell(0, 0)[0]}`);
  const finalDevice = surface.device;
  surface.dispose();
  assert((await finalDevice.lost).reason === 'destroyed' && lost.length === 2, 'dispose releases the device without recovery');
  terminal.free();
  assert(gpuErrors.length === 0, `GPU validation: ${gpuErrors.join('\n')}`);
  GPUQueue.prototype.submit = submit;
  const { vendor, architecture, isFallbackAdapter } = adapter.info;
  return { adapter: [vendor, architecture, isFallbackAdapter ? 'software' : 'hardware'].join(' '), samples: samples.length };
}

// Check actual glyph pixels and the independent, unmodified terminal state.
async function checkCellAnimations() {
  const assert = (ok, message) => { if (!ok) throw new Error(message); };
  const { createWebGpuSurface, createWebGpuTerminal } = await import('/webgpu.js');
  const terminal = await createWebGpuTerminal(20, 5, { scrollbackLines: 100 });
  const canvas = document.createElement('canvas');
  const errors = [];
  const surface = await createWebGpuSurface({ canvas, terminal, fonts: ['/fonts/latin.ttf'], onError: e => errors.push(e) });
  const write = text => terminal.feed(new TextEncoder().encode(text));
  const draw = () => {
    assert(surface.render(), 'a changed region or viewport should redraw');
    const ctx = new OffscreenCanvas(canvas.width, canvas.height).getContext('2d');
    ctx.drawImage(canvas, 0, 0);
    const { cellWidth: w, cellHeight: h } = surface.geometry;
    return (x, y) => ctx.getImageData(x * w, y * h, w, h).data;
  };
  const red = pixels => pixels.some((v, i) => i % 4 === 0 && v > 100 && pixels[i + 1] < 40);
  const green = pixels => pixels.some((v, i) => i % 4 === 1 && v > 100 && pixels[i - 1] < 40);
  write('\x1b[2 qold\r\nold\r\nold\r\nold\r\n.abc  label\r\n.def  field\r\n.ghi  tail\r\n');
  terminal.scrollToRow(0); // The cursor belongs to the live grid, not this viewport.
  let calls = 0;
  const options = { column: 1, row: { fromCursor: -3 }, columns: 3, rows: 3, intervalMs: 60000,
    frame() {
      calls++;
      return ['\x1b[38;2;255;0;0m###\x1b[0m', '   ', '\x1b[38;2;0;255;0m###\x1b[39m'];
    } };
  const animation = surface.animateCells(options);
  write('$ ');
  terminal.scrollToBottom();
  const original = terminal.frame();
  let pixels = draw();
  assert(calls === 1 && red(pixels(1, 1)) && green(pixels(1, 3)), 'colored animation follows the printed block');
  assert(terminal.frame() === original && surface.nextDeadline > 0, 'prompt, cursor, text and animation deadline');
  const label = pixels(6, 1).join();
  const cursor = pixels(2, 4).join();
  terminal.select(1, 4, 3, 6, true);
  pixels = draw();
  assert(!red(pixels(1, 1)) && terminal.selectionText() === 'abc\ndef\nghi', 'select and copy the static block');
  terminal.clearSelection();
  terminal.scrollToRow(0);
  pixels = draw();
  assert(red(pixels(1, 4)) && pixels(6, 4).join() === label, 'bottom clipping preserves the label');
  terminal.scrollToBottom();
  write('\r\nmore\r\nmore');
  pixels = draw();
  assert(green(pixels(1, 1)) && !red(pixels(1, 0)), 'top clipping preserves the frame row index');
  write('\r\nmore\r\nmore');
  draw();
  assert(calls === 1 && surface.nextDeadline === null, 'no animation deadline outside the viewport');
  terminal.scrollToRow(4);
  const history = terminal.frame();
  pixels = draw();
  assert(calls === 2 && red(pixels(1, 0)) && green(pixels(1, 2)), 'returning to history resumes immediately');
  assert(terminal.frame() === history && pixels(6, 0).join() === label, 'history stays put during animation');
  write('\x1b[?1049h\x1b[?25lother');
  draw();
  assert(calls === 2 && surface.nextDeadline === null, 'alternate screen suspends animation');
  write('\x1b[?1049l');
  terminal.scrollToRow(4);
  pixels = draw();
  assert(calls === 3 && red(pixels(1, 0)), 'primary screen resumes');
  animation.dispose();
  animation.dispose();
  pixels = draw();
  assert(!red(pixels(1, 0)) && !green(pixels(1, 2)) && surface.nextDeadline === null, 'dispose restores static cells');
  terminal.scrollToBottom();
  write('\x1b[?25h\x1b[2 q\x1b[2J\x1b[H.abc  label\r\n.def  field\r\n.ghi  tail\r\n\r\n$ ');
  surface.animateCells({ ...options, row: 0, frame: () => ['abc', '\x1b[2Jdef', 'ghi'] });
  pixels = draw();
  assert(errors.length === 1 && surface.nextDeadline === null && pixels(2, 4).join() === cursor, 'invalid frames cannot write controls or move the cursor');
  const active = surface.animateCells({ ...options, row: 0 });
  draw();
  write('\x1b[2J');
  draw();
  assert(surface.nextDeadline === null && errors.length === 1, 'erasing the block retires it');
  surface.dispose();
  active.dispose();
  terminal.free();
  return 'colored cells, selection, clipping, history, alternate screen, disposal and clear';
}

// Failed downloads and recovery must report, keep the terminal usable, and accept a retry.
async function checkFailures() {
  const assert = (value, message) => { if (!value) throw new Error(message); };
  const block = (...paths) => fetch(`/check/block?${paths.join(',')}`);
  const { createWebGpuSurface, createWebGpuTerminal, FontLoadError, JAPANESE_RANGES, WebGpuUnavailableError } = await import('/webgpu.js');
  const encoder = new TextEncoder();
  const terminal = await createWebGpuTerminal(20, 4);
  const canvas = document.createElement('canvas');
  document.body.append(canvas);
  const errors = [];
  let reported = null;
  const nextError = () => new Promise(resolve => { reported = resolve; });
  let deviceHook = () => {};
  const latin = { source: '/fonts/latin.ttf' };
  const options = { canvas, terminal, fonts: [latin, '/fonts/latin-bold.ttf', { source: '/fonts/japanese.otf', ranges: JAPANESE_RANGES }],
    onDevice: device => deviceHook(device), onError: error => { errors.push(error); reported?.(error); } };
  const rejection = promise => promise.then(() => null, error => error);
  const count = pattern => performance.getEntriesByType('resource').filter(entry => entry.name.includes(pattern)).length;

  await block('/fonts/latin.ttf');
  const essential = await rejection(createWebGpuSurface({ ...options, canvas: document.createElement('canvas') }));
  assert(essential instanceof FontLoadError && essential.source === '/fonts/latin.ttf' && /404/.test(essential.message), `the first font is essential: ${essential}`);
  assert(errors.length === 0, 'a rejection is not reported twice');

  await block('/fonts/latin-bold.ttf', '/fonts/japanese.otf');
  const surface = await createWebGpuSurface(options);
  assert(errors.length === 1 && errors[0].source === '/fonts/latin-bold.ttf', 'a missing bold font does not stop the terminal');
  const grid = surface.fit(400, 100, 1);
  terminal.resize(grid.columns, grid.rows);
  const feed = text => terminal.feed(encoder.encode(text));
  const pixels = () => { surface.invalidate(); surface.setTheme({}); surface.render({ time: 1 });
    const copy = new OffscreenCanvas(canvas.width, canvas.height).getContext('2d'); copy.drawImage(canvas, 0, 0);
    return copy.getImageData(0, 0, canvas.width, canvas.height).data.join(); };
  feed('\x1b[?25l\x1b[1mbold\x1b[0m 鬱');
  let failed = nextError();
  pixels();
  assert((await failed).source === '/fonts/japanese.otf', 'a failed optional font is reported');
  const boxes = pixels();
  assert(errors.length === 2, 'a failed font does not load on every frame');
  await block();
  const loads = count('japanese.otf');
  let changed = new Promise(resolve => { surface.onInvalidate = () => { if (count('japanese.otf') > loads) resolve(); }; });
  surface.retryFonts();
  surface.render({ time: 1 });
  await changed;
  await new Promise(resolve => setTimeout(resolve, 100));
  const complete = pixels();
  assert(complete !== boxes && errors.length === 2, 'retryFonts loads fonts that failed');

  // A damaged file must not stop later fonts from loading.
  const damaged = new Uint8Array(await (await fetch('/fonts/latin.ttf')).arrayBuffer()).slice(0, 200);
  await surface.setFonts([latin, damaged, '/fonts/latin-bold.ttf', '/fonts/japanese.otf']);
  assert(errors.length === 3 && errors[2] instanceof FontLoadError && errors[2].source === damaged, `a damaged font is reported: ${errors[2]}`);
  assert(pixels() === complete, 'other fonts still draw');
  const older = surface.setFonts([{ source: () => new Promise(resolve => setTimeout(resolve, 50, '/fonts/latin-bold.ttf')) }]);
  const newer = surface.setFonts([latin, '/fonts/latin-bold.ttf', '/fonts/japanese.otf']);
  assert((await Promise.all([older, newer]))[0] === null && pixels() === complete, 'the latest fonts win');

  // No adapter after a loss: the terminal still accepts output, and recover() can be repeated.
  const { requestAdapter } = GPU.prototype;
  GPU.prototype.requestAdapter = async () => null;
  failed = nextError();
  surface.device.destroy();
  const unavailable = await failed;
  assert(unavailable instanceof WebGpuUnavailableError && unavailable.code === 'no-device' && !surface.ready, `recovery failure is reported: ${unavailable}`);
  feed('\r\nwhile lost');
  assert(surface.render() === false, 'rendering waits for a device');
  assert(await rejection(surface.recover()) instanceof WebGpuUnavailableError, 'a retry can fail again');
  assert(await rejection(surface.setEffects([])) instanceof WebGpuUnavailableError, 'effects report the missing device');
  await surface.setFonts([latin, '/fonts/latin-bold.ttf', '/fonts/japanese.otf']);
  assert(surface.setFont({ size: 20 }).columns < grid.columns, 'a font change while the device is lost gives its grid');
  surface.setFont({ size: 16 });
  GPU.prototype.requestAdapter = requestAdapter;

  // The application's own setup can also fail during recovery.
  deviceHook = async () => { throw new Error('pipeline setup failed'); };
  assert((await rejection(surface.recover()))?.message === 'pipeline setup failed' && !surface.ready, 'drawing waits for a complete onDevice');
  // A device that dies during onDevice is replaced again.
  let setups = 0;
  deviceHook = async device => { if (++setups === 1) { device.destroy(); await device.lost; } };
  changed = new Promise(resolve => { surface.onInvalidate = () => { if (setups === 2 && surface.ready) resolve(); }; });
  await surface.recover();
  await changed;
  const recovered = pixels();
  feed('\x1b[2;1H\x1b[K');
  assert(recovered !== complete && pixels() === complete, 'the recovered surface shows the current terminal');

  // Disposal during a failing recovery releases everything quietly.
  const before = errors.length;
  GPU.prototype.requestAdapter = async () => null;
  surface.device.destroy();
  await surface.device.lost;
  const pending = rejection(surface.recover());
  surface.dispose();
  await pending;
  GPU.prototype.requestAdapter = requestAdapter;
  assert(errors.length === before, 'a disposed surface reports nothing');
  terminal.free();
  canvas.remove();
  return 'passed';
}

// A pane may close or fail to rebuild its own pipelines while its siblings recover.
async function checkPool() {
  const { WebGpuPool, createWebGpuSurface, createWebGpuTerminal } = await import('/webgpu.js');
  const assert = (value, message) => { if (!value) throw new Error(message); };
  const pool = new WebGpuPool();
  const fonts = [await (await fetch('/fonts/latin.ttf')).arrayBuffer()];
  const encoder = new TextEncoder();
  const pane = async (options = {}) => {
    const terminal = await createWebGpuTerminal(12, 3);
    const canvas = document.createElement('canvas');
    const surface = await createWebGpuSurface({ canvas, terminal, pool, fonts, ...options });
    return { surface, write: text => terminal.feed(encoder.encode(text)),
      dispose() { surface.dispose(); terminal.free(); } };
  };
  let failSetup = false;
  let report;
  const failed = new Promise(resolve => { report = resolve; });
  const [first, second, third] = await Promise.all([pane(), pane({
    onDevice() { if (failSetup) throw new Error('pane setup failed'); },
    onError: report,
  }), pane()]);
  const old = first.surface.device;
  assert(second.surface.device === old && third.surface.device === old, 'concurrent panes share one device');
  first.write('first');
  second.write('second');
  assert(first.surface.render() && second.surface.render(), 'both panes draw');
  first.surface.suspended = true;
  first.write(' hidden');
  assert(!first.surface.render() && first.surface.nextDeadline === null, 'suspended pane does not draw or wake');
  first.surface.suspended = false;
  assert(first.surface.render(), 'resume draws buffered output');
  third.dispose();
  second.write(' still live');
  assert(second.surface.render() && second.surface.device === old, 'closing a sibling preserves the device');

  failSetup = true;
  const recovered = new Promise(resolve => {
    first.surface.onInvalidate = () => { if (first.surface.ready && first.surface.device !== old) resolve(); };
  });
  old.destroy();
  await recovered;
  assert((await failed).message === 'pane setup failed' && !second.surface.ready, 'failure stays local');
  const replacement = first.surface.device;
  assert(first.surface.render(), 'the other pane recovers and repaints');
  failSetup = false;
  await second.surface.recover();
  assert(second.surface.device === replacement && second.surface.render(), 'retry rejoins the same device');
  first.dispose();
  second.dispose();
  assert((await replacement.lost).reason === 'destroyed', 'last pane releases the device');
  const entered = Promise.withResolvers();
  const resume = Promise.withResolvers();
  let initial;
  const next = await pane({ onDevice(device) {
    if (!initial) { initial = device; return; }
    entered.resolve(device);
    return resume.promise;
  } });
  assert(next.surface.device !== replacement && next.surface.render(), 'an empty pool can be used again');
  initial.destroy();
  const held = await entered.promise;
  const recovering = next.surface.recover();
  next.dispose();
  // Reuse the pool before resolving the callback, so a leaked lease fails without a timeout.
  const fresh = await pane();
  assert(fresh.surface.device !== held, 'a pending host callback must not retain the last device');
  assert((await held.lost).reason === 'destroyed', 'dispose releases the replacement during host setup');
  resume.resolve();
  await recovering;
  assert(fresh.surface.render(), 'late setup completion leaves the new generation intact');
  fresh.dispose();

  const live = new Set();
  const errors = [];
  const blocked = Promise.withResolvers();
  const obsolete = Promise.withResolvers();
  let closed = false;
  let timer;
  const deadline = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error('shared recovery did not finish')), 10000);
  });
  const bounded = promise => Promise.race([promise, deadline]);
  const open = options => bounded(pane({ ...options, onError: error => errors.push(error) }).then(value => {
    if (closed) { value.dispose(); throw new Error('shared recovery already ended'); }
    live.add(value);
    return value;
  }));
  const readyAfter = (value, device) => bounded(new Promise(resolve => {
    const check = () => {
      if (!value.surface.ready || value.surface.device === device) return;
      value.surface.onInvalidate = null;
      resolve(value.surface.device);
    };
    value.surface.onInvalidate = check;
    check();
  }));
  const dispose = value => { live.delete(value); value.surface.onInvalidate = null; value.dispose(); };
  const unhandled = event => errors.push(event.reason);
  globalThis.addEventListener('unhandledrejection', unhandled);
  let turn;
  try {
    let original;
    let heldDevice;
    let left = await open({ onDevice(device) {
      if (!original) { original = device; return; }
      if (!heldDevice) {
        heldDevice = device;
        blocked.resolve(device);
        return obsolete.promise;
      }
    } });
    let right = await open();
    assert(right.surface.device === original, 'recovery panes share the original device');
    const siblingReady = readyAfter(right, original);
    original.destroy();
    const heldReplacement = await bounded(blocked.promise);
    assert(await siblingReady === heldReplacement, 'the sibling joins the held replacement');
    assert(left.surface.device === heldReplacement && !left.surface.ready, 'one pane waits for host setup');
    const recoveringHeld = left.surface.recover();
    const rejoined = Promise.all([readyAfter(left, heldReplacement), readyAfter(right, heldReplacement)]);
    heldReplacement.destroy();
    const [thirdDevice, siblingDevice] = await bounded(rejoined);
    await bounded(recoveringHeld);
    assert(thirdDevice !== original && thirdDevice !== heldReplacement && siblingDevice === thirdDevice,
      'both panes rejoin a third device before obsolete setup settles');
    left.write('held recovered');
    right.write('peer recovered');
    assert(left.surface.render() && right.surface.render(), 'both panes render while obsolete setup is pending');
    await bounded(thirdDevice.queue.onSubmittedWorkDone());

    obsolete.reject(new Error('obsolete host setup failed'));
    // A task boundary lets a stale, unobserved rejection reach the browser error handler.
    turn = new MessageChannel();
    await bounded(new Promise(resolve => {
      turn.port1.onmessage = resolve;
      turn.port2.postMessage(null);
    }));
    assert(errors.length === 0, 'obsolete setup rejection reports no errors');
    left.write(' still healthy');
    right.write(' still healthy');
    assert(left.surface.render() && right.surface.render(), 'obsolete rejection leaves both panes rendering');
    await bounded(thirdDevice.queue.onSubmittedWorkDone());

    for (let cycle = 0; cycle < 2; cycle++) {
      const previous = left.surface.device;
      dispose(left);
      dispose(right);
      assert((await bounded(previous.lost)).reason === 'destroyed', 'disposing both panes releases their device');
      [left, right] = await Promise.all([open(), open()]);
      assert(left.surface.device !== previous && left.surface.device === right.surface.device,
        'recreated panes share a new device');
      left.write('new left');
      right.write('new right');
      assert(left.surface.render() && right.surface.render(), 'recreated panes both render');
      await bounded(left.surface.device.queue.onSubmittedWorkDone());
    }
    const lastDevice = left.surface.device;
    dispose(left);
    dispose(right);
    assert((await bounded(lastDevice.lost)).reason === 'destroyed', 'the final panes release their device');
    assert(errors.length === 0, 'recovery and repeated recreation report no errors');
  } finally {
    closed = true;
    clearTimeout(timer);
    obsolete.resolve();
    turn?.port1.close();
    turn?.port2.close();
    globalThis.removeEventListener('unhandledrejection', unhandled);
    for (const value of live) dispose(value);
  }
  return 'passed';
}

async function measure() {
  const { createWebGpuSurface, createWebGpuTerminal } = await import('/webgpu.js');
  const encoder = new TextEncoder();
  const run = async hosted => {
    const terminal = await createWebGpuTerminal(160, 40, { scrollbackLines: 5000 });
    const canvas = document.createElement('canvas');
    document.body.append(canvas);
    const clear = () => {};
    const surface = await createWebGpuSurface({ canvas, terminal, fonts: ['/fonts/latin.ttf', '/fonts/japanese.otf'], ...(hosted ? { below: clear, above: clear } : {}) });
    const time = async (count, step) => {
      for (let i = 0; i < 30; i++) { step(i); surface.render(); }
      await surface.device.queue.onSubmittedWorkDone();
      const start = performance.now();
      for (let i = 0; i < count; i++) { step(i); surface.render(); }
      return Number(((performance.now() - start) / count).toFixed(3));
    };
    const line = 'The quick brown fox 0123456789 '.repeat(8).slice(0, 152);
    const kanji = Array.from({ length: 2400 }, (_, i) => String.fromCodePoint(0x4e00 + i)).join('');
    const report = {
      cursor: await time(300, i => terminal.feed(encoder.encode(`\x1b[${1 + i % 40};5H`))),
      oneRow: await time(300, i => terminal.feed(encoder.encode(`\x1b[5;1H${i}`))),
      scroll: await time(300, i => terminal.feed(encoder.encode(`${line}${i}\r\n`))),
      japanese: await time(300, i => terminal.feed(encoder.encode(`${kanji.slice(i * 7, i * 7 + 70)}\r\n`))),
      ...(hosted ? { graphicsEveryFrame: await time(300, i => { terminal.feed(encoder.encode(`\x1b[5;1H${i}`)); surface.invalidate(); }) } : {}),
    };
    surface.dispose();
    terminal.free();
    canvas.remove();
    return report;
  };
  return { grid: '160x40', terminal: await run(false), withHostLayers: await run(true) };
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

async function checkMountedHiddenResize() {
  const { surface, terminal } = terminalDemo;
  const viewport = document.querySelector('#viewport');
  const originalColumns = terminal.columns;
  const original = [originalColumns, terminal.rows].join();
  const width = viewport.style.width;
  const painted = () => [viewport.dataset.columns, viewport.dataset.rows].join();
  const changeWidth = value => new Promise(resolve => {
    const observer = new ResizeObserver(() => {
      observer.disconnect();
      requestAnimationFrame(resolve);
    });
    observer.observe(viewport);
    viewport.style.width = value;
  });
  surface.suspended = true;
  try {
    if (!surface.evict()) throw new Error('mounted pane did not evict');
    await changeWidth(`${Math.floor(viewport.clientWidth * 0.7)}px`);
    if (terminal.columns >= originalColumns || painted() !== original) {
      throw new Error('hidden resize must change the live terminal, not the last painted grid');
    }
    await changeWidth(width);
    if ([terminal.columns, terminal.rows].join() !== original) {
      throw new Error('hidden A→B→A resize did not restore the live terminal dimensions');
    }
  } finally {
    viewport.style.width = width;
    surface.suspended = false;
  }
  await new Promise(requestAnimationFrame);
}

async function checkContract(browser) {
  await browser.open('/blank.html');
  const start = requested.length;
  console.log('Standalone WebGPU', await browser.run(checkHostContract.toString()));
  assert(!requested.slice(start).some(path => path.startsWith('/fonts/')), 'standalone hosts never request terminal fonts');
  console.log('Glyph coverage', await browser.run(checkCoverageContract.toString(), Boolean(browser.screenshot && process.env.BROWSER_EVIDENCE_DIR)));
  await browser.screenshot?.('glyph-coverage');
  assert.deepEqual(browser.errors ?? [], []);
}

const software = process.argv.includes('--software');
const contractOnly = process.argv.includes('--contract');
if (process.argv.includes('--firefox')) {
  const firefox = await launchFirefox();
  try {
    if (contractOnly) await checkContract(firefox);
    else {
      await firefox.open('/blank.html');
      console.log(`Firefox ${firefox.version} surface`, await firefox.run(checkSurface.toString()));
      console.log('Cell animation', await firefox.run(checkCellAnimations.toString()));
      console.log('Surface memory', await firefox.run(checkSurfaceMemory.toString()));
      console.log('Shared device', await firefox.run(checkPool.toString()));
      console.log('Failures', await firefox.run(checkFailures.toString()));
    }
  } finally { await firefox.close(); server.close(); }
  process.exit();
}
const flags = software ? ['--enable-unsafe-webgpu', '--use-webgpu-adapter=swiftshader', '--enable-unsafe-swiftshader', '--ignore-gpu-blocklist',
  '--enable-features=Vulkan', '--use-vulkan=swiftshader', '--use-angle=swiftshader']
  : ['--enable-unsafe-webgpu', '--enable-features=Vulkan', '--use-angle=vulkan'];
if (contractOnly) {
  let chrome;
  try {
    chrome = await launch(flags);
    await checkContract(chrome);
  } finally { await chrome?.close(); server.close(); }
  process.exit();
}
let browser;
try {
  browser = await launch(flags);
  await browser.open('/blank.html');
  await browser.run(`() => import('/client.js').then(() => {})`);
  assert(!requested.some(path => path.includes('webgpu')), 'other clients never request the WebGPU module');
  console.log('Surface', await browser.run(checkSurface.toString()));
  assert.deepEqual(browser.errors, []);
  console.log('Cell animation', await browser.run(checkCellAnimations.toString()));
  console.log('Surface memory', await browser.run(checkSurfaceMemory.toString()));
  console.log('Shared device', await browser.run(checkPool.toString()));
  console.log('Failures', await browser.run(checkFailures.toString()));
  assert.deepEqual(browser.errors, []);
  await checkContract(browser);
  if (!software) console.log('CPU milliseconds per frame', await browser.run(measure.toString()));

  const { settle, text, type, key, command, mouse, place } = await checkDemo(browser);
  await browser.run(`async () => { while (!performance.getEntriesByType('resource').some(entry => entry.name.includes('japanese') && entry.responseEnd)) await new Promise(resolve => setTimeout(resolve, 20)); }`);
  await settle();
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
  assert(after.width <= after.css * 2 && after.width > after.css * 2 - after.cellWidth, 'the canvas fills whole cells');
  await browser.screenshot('resized');
  await browser.run(checkMountedHiddenResize.toString());
  await key('Tab', 9, 8);
  assert.notEqual(await browser.run('() => document.activeElement.className'), 'terminal-local-input', 'Shift+Tab leaves the terminal');
  // A lost device returns while the mounted terminal keeps working.
  await browser.run(`async () => { terminalDemo.surface.device.destroy(); await new Promise(resolve => setTimeout(resolve, 20));
    while (!terminalDemo.surface.ready) await new Promise(resolve => setTimeout(resolve, 20)); terminalDemo.session.focus(); }`);
  await command('echo 復旧しました');
  assert.match(await text(), /復旧しました\n\$$/);
  await browser.screenshot('recovered');
  await browser.run('() => { terminalDemo.session.dispose(); terminalDemo.surface.dispose(); }');
  assert.deepEqual(browser.errors, []);
  await browser.close();

  // Without a GPU the same mount shows plain text.
  browser = await launch(['--disable-gpu', '--disable-features=WebGPU,WebGPUService']);
  requested.length = 0;
  const fallback = await checkDemo(browser);
  assert(!requested.some(path => /pkg-webgpu|fonts/.test(path) && !path.endsWith('fonts.js')), 'the fallback downloads no GPU module or fonts');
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
