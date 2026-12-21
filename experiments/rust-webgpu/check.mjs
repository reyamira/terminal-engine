// See README.md for the build. node experiments/rust-webgpu/check.mjs [--software]  (software skips timing)
import { spawn } from 'node:child_process';
import { createServer } from 'node:http';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { extname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const repo = fileURLToPath(new URL('../../', import.meta.url));
const mounts = { rust: 'experiments/rust-webgpu/pkg', sdk: 'crates/wasm/example', fonts: 'target/experiment-fonts' };
const types = { '.js': 'text/javascript', '.wasm': 'application/wasm' };
const server = createServer(async (request, response) => {
  const [, mount, ...rest] = request.url.split('/');
  if (mount === 'page') return response.writeHead(200, { 'content-type': 'text/html' }).end('<!doctype html><body style="margin:0;background:#333">');
  try {
    const body = await readFile(join(repo, mounts[mount], ...rest));
    response.writeHead(200, { 'content-type': types[extname(request.url)] ?? 'application/octet-stream' }).end(body);
  } catch { response.writeHead(404).end(); }
});
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));

async function check(timing) {
  const results = {};
  const assert = (value, message) => { if (!value) throw new Error(message); };
  const rust = await import('/rust/rust_webgpu.js');
  await rust.default();
  const { LiveTerminal, default: init } = await import('/sdk/pkg/terminal_engine_wasm.js');
  await init();
  const { createWebGpuSurface, PAINT_FORMAT } = await import('/sdk/webgpu.js');
  const { measureFont } = await import('/sdk/glyphs.js');
  const files = await Promise.all(['mono-regular.ttf', 'mono-bold.ttf', 'jp.otf'].map(async name =>
    new Uint8Array(await (await fetch(`/fonts/${name}`)).arrayBuffer())));
  for (const [name, data, weight] of [['TermMono', files[0], '400'], ['TermMono', files[1], '700'], ['TermJP', files[2], '400']]) {
    document.fonts.add(await new FontFace(name, data, { weight }).load());
  }
  const family = 'TermMono, TermJP';
  const encoder = new TextEncoder();
  const gpuErrors = [];
  const canvasOf = (width, height) => {
    const canvas = document.createElement('canvas');
    Object.assign(canvas, { width, height });
    canvas.style.display = 'block';
    document.body.append(canvas);
    return canvas;
  };
  const read = canvas => {
    const context = new OffscreenCanvas(canvas.width, canvas.height).getContext('2d');
    context.drawImage(canvas, 0, 0);
    return context.getImageData(0, 0, canvas.width, canvas.height);
  };
  async function rustTerminal(columns, rows, size) {
    const metrics = measureFont({ family, size }, 1);
    const canvas = canvasOf(columns * metrics.cellWidth, rows * metrics.cellHeight);
    const terminal = await rust.RustTerminal.create(canvas, columns, rows, files, ['Noto Sans Mono', 'Noto Sans Mono CJK JP'],
      size, metrics.cellWidth, metrics.cellHeight, metrics.baseline);
    terminal.device.addEventListener('uncapturederror', event => gpuErrors.push(event.error.message));
    return { canvas, terminal, metrics, feed: text => terminal.feed(encoder.encode(text)), render: (time = 1, compose) => terminal.render(time, compose),
      done: () => terminal.device.queue.onSubmittedWorkDone(), dispose() { terminal.free(); canvas.remove(); } };
  }
  async function jsTerminal(columns, rows, size, options = {}) {
    const metrics = measureFont({ family, size }, 1);
    const canvas = canvasOf(1, 1);
    const terminal = LiveTerminal.withOptions(columns, rows, { scrollbackLines: 5000, imageBytes: 32 << 20 });
    const surface = await createWebGpuSurface({ canvas, terminal, font: { family, size }, ...options });
    surface.focused = true;
    surface.fit(columns * metrics.cellWidth, rows * metrics.cellHeight, 1);
    return { canvas, terminal, metrics, surface, feed: text => terminal.feed(encoder.encode(text)), render: (time = 1) => surface.render({ time }),
      done: () => surface.device.queue.onSubmittedWorkDone(), dispose() { surface.dispose(); terminal.free(); canvas.remove(); } };
  }
  const pixel = (image, x, y) => [...image.data.subarray((y * image.width + x) * 4, (y * image.width + x) * 4 + 3)];
  const near = (a, b, tolerance = 2) => a.every((value, index) => Math.abs(value - b[index]) <= tolerance);
  const expect = (image, x, y, color, label, tolerance) => assert(near(pixel(image, x, y), color, tolerance), `${label}: ${pixel(image, x, y)} is not ${color}`);

  // 1. One canvas: JS graphics, Rust text, Rust images and WGSL effects on the Rust device.
  {
    const t = await rustTerminal(40, 10, 16);
    const { cellWidth: w, cellHeight: h } = t.metrics;
    const { device } = t.terminal;
    assert(device instanceof GPUDevice, 'as_webgpu() exposes a real GPUDevice');
    const module = device.createShaderModule({ code: `
      @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f { return vec4f(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0); }
      @fragment fn red() -> @location(0) vec4f { return vec4f(1.0, 0.0, 0.0, 1.0); }
      @fragment fn blue() -> @location(0) vec4f { return vec4f(0.0, 0.0, 1.0, 1.0); }` });
    const pipeline = entryPoint => device.createRenderPipeline({ layout: 'auto', vertex: { module }, fragment: { module, entryPoint, targets: [{ format: PAINT_FORMAT }] } });
    const pipelines = { below: pipeline('red'), above: pipeline('blue') };
    const areas = { below: [20 * w, 0, 10 * w, 4 * h], above: [24 * w, 2 * h, 2 * w, 2 * h] };
    const order = [];
    const compose = (stage, texture) => {
      order.push(stage);
      const commands = device.createCommandEncoder();
      const pass = commands.beginRenderPass({ colorAttachments: [{ view: texture.createView({ format: PAINT_FORMAT }), loadOp: 'load', storeOp: 'store' }] });
      pass.setPipeline(pipelines[stage]);
      pass.setScissorRect(...areas[stage]);
      pass.draw(3);
      pass.end();
      device.queue.submit([commands.finish()]);
    };
    const red = btoa(String.fromCharCode(0, 255, 0, 255));
    t.feed('\x1b[?25l\x1b]11;#102030\x07\x1b]10;#e0e0e0\x07\x1b[2J\x1b[1;21H\x1b[48;2;200;160;40m  \x1b[0m\x1b[2;21H██日本'
      + `\x1b[3;1H\x1b_Ga=T,f=32,s=1,v=1,i=3,c=4,r=2,q=2;${red}\x1b\\\x1b[3;21H\x1b_Ga=T,f=32,s=1,v=1,i=4,c=6,r=2,q=2;${red}\x1b\\`);
    t.render(1, compose);
    const plain = read(t.canvas);
    assert(order.join() === 'below,above', `stages: ${order}`);
    const at = (column, row) => [Math.floor((column + 0.5) * w), Math.floor((row + 0.5) * h)];
    const samples = [['terminal background', at(10, 5), [16, 32, 48]], ['JS graphics below cells', at(28, 0), [255, 0, 0]],
      ['Rust cell over JS graphics', at(20, 0), [200, 160, 40]], ['Rust text over JS graphics', at(20, 1), [224, 224, 224]],
      ['Rust image', at(1, 3), [0, 255, 0]], ['Rust image over JS graphics', at(21, 3), [0, 255, 0]], ['JS graphics over Rust image', at(24, 3), [0, 0, 255]]];
    for (const [label, [x, y], color] of samples) expect(plain, x, y, color, label);
    let ink = 0;
    for (let y = h; y < 2 * h; y++) for (let x = 22 * w; x < 26 * w; x++) if (!near(pixel(plain, x, y), [255, 0, 0], 40)) ink++;
    assert(ink > 40, `Japanese over JS graphics: ${ink}`);
    // The effect must cover application graphics as well as terminal cells.
    await t.terminal.setEffects(['fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32> { return vec4<f32>(color.a - color.rgb, color.a); }']);
    t.render(2, compose);
    const inverted = read(t.canvas);
    for (const [label, [x, y], color] of samples) expect(inverted, x, y, color.map(value => 255 - value), `after effect, ${label}`);
    await t.terminal.setEffects([]);
    t.render(3, compose);
    t.render(4, compose);
    const again = read(t.canvas);
    assert(again.data.every((value, index) => Math.abs(value - plain.data[index]) <= 1), 'repeated frames are stable');
    t.render(5);
    let rejected = false;
    await t.terminal.setEffects(['broken(']).catch(() => { rejected = true; });
    assert(rejected, 'invalid WGSL is rejected');
    await t.done();
    assert(gpuErrors.length === 0, `GPU errors: ${gpuErrors}`);
    device.destroy();
    await device.lost;
    await new Promise(resolve => setTimeout(resolve, 20));
    results.composition = { samples: samples.length * 2, encoders: 'JS submits its own encoders between Rust submissions',
      lossReported: Boolean(t.terminal.deviceLoss()) };
  }

  // 2. The same bytes, fonts and cells through both renderers.
  const sample = ['\x1b[?25l\x1b]11;#10151b\x07\x1b]10;#e4edf6\x07\x1b[2J\x1b[H┌──────┬──────┐ ╔══════╦══════╗ ╭──────╮ ▁▂▃▄▅▆▇█',
    '│ 日本 │ 受信 │ ║ 週末 ║ 予定 ║ │ 写真 │ ░▒▓ ▚▞ ▌▐', '├──────┼──────┤ ╠══════╬══════╣ ╰──────╯ ┏━━━┓ ╱╲',
    '│ ひらがな    │ ║ カタカナ     ║ ┄┄┄┄ ┆ ┃ ┃ ┗━━━┛ ╲╱', '└─────────────┘ ╚══════════════╝ \x1b[1mBold 太字\x1b[0m \x1b[3mItalic\x1b[0m',
    '\x1b[31mred \x1b[32mgreen \x1b[34mblue\x1b[0m \x1b[4munder\x1b[0m \x1b[4:3mcurly\x1b[0m \x1b[9mstrike\x1b[0m \x1b[7minverse 反転\x1b[0m \x1b[2mfaint\x1b[0m',
    'fi fl != => -> 0O 1lI  "鬱 龍 麗 響"  \x1b[38;2;30;30;30;48;2;230;230;230m dark on light 明朝 \x1b[0m'].join('\r\n');
  results.fidelity = {};
  for (const size of [16, 32]) {
    const images = {};
    for (const [name, make] of [['rust', rustTerminal], ['js', jsTerminal]]) {
      const t = await make(64, 8, size);
      t.feed(sample);
      t.render();
      images[name] = read(t.canvas);
      images.metrics = t.metrics;
    }
    const { cellWidth: w, cellHeight: h } = images.metrics;
    // A line must be unbroken across cell borders. Count dark pixels on its best scan line.
    const luminance = (image, x, y) => { const [r, g, b] = pixel(image, x, y); return (r + g + b) / 3; };
    const gaps = image => {
      const horizontal = (fromColumn, count, row) => Math.min(...Array.from({ length: h }, (_, dy) => { let missing = 0;
        for (let x = fromColumn * w; x < (fromColumn + count) * w; x++) if (luminance(image, x, row * h + dy) < 90) missing++; return missing; }));
      const vertical = (column, fromRow, count) => Math.min(...Array.from({ length: w }, (_, dx) => { let missing = 0;
        for (let y = fromRow * h; y < (fromRow + count) * h; y++) if (luminance(image, column * w + dx, y) < 90) missing++; return missing; }));
      return { light: horizontal(1, 6, 0) + vertical(0, 1, 3), double: horizontal(17, 6, 0) + vertical(16, 1, 3), heavy: horizontal(42, 3, 2) };
    };
    let differing = 0;
    let total = 0;
    for (let at = 0; at < images.js.data.length; at += 4) { const d = Math.abs(images.js.data[at + 1] - images.rust.data[at + 1]); total += d; if (d > 32) differing++; }
    results.fidelity[`${size}px`] = { cell: `${w}x${h}`, gapPixelsRust: gaps(images.rust), gapPixelsJs: gaps(images.js),
      pixelsDifferingOver32: `${(400 * differing / images.js.data.length).toFixed(2)}%`, meanDifference: (4 * total / images.js.data.length).toFixed(2) };
  }

  if (!timing) return results;

  // 3. CPU time to feed and record a frame, and time until the GPU finished a burst.
  const columns = 160;
  const rows = 40;
  const pangram = 'The quick brown fox 0123456789 '.repeat(8).slice(0, columns - 8);
  let glyph = 0;
  const kanji = Array.from({ length: 2400 }, (_, i) => String.fromCodePoint(0x4e00 + i)).join('');
  const workloads = {
    cursor: i => `\x1b[${1 + i % rows};5H`, oneRow: i => `\x1b[5;1H${i}`, scroll: i => `${pangram}${i}\r\n`,
    fullColor: i => '\x1b[H' + Array.from({ length: rows }, (_, y) => `\x1b[38;5;${16 + (i + y) % 200}m${pangram}`).join('\r\n'),
    japanese: () => { glyph = (glyph + 70) % 2300; return kanji.slice(glyph, glyph + 70) + '\r\n'; },
  };
  results.timing = { grid: `${columns}x${rows}`, unit: 'ms per frame, median of 5 runs of 100' };
  const median = values => values.sort((a, b) => a - b)[values.length >> 1];
  async function time(t, work, render = i => t.render(i / 60)) {
    for (let i = 0; i < 60; i++) { t.feed(work(i)); render(i); }
    await t.done();
    const cpu = [];
    const complete = [];
    for (let run = 0; run < 5; run++) {
      const start = performance.now();
      for (let i = 0; i < 100; i++) { t.feed(work(i)); render(i); }
      cpu.push((performance.now() - start) / 100);
      await t.done();
      complete.push((performance.now() - start) / 100);
    }
    return { cpu: Number(median(cpu).toFixed(3)), throughGpu: Number(median(complete).toFixed(3)) };
  }
  for (const [name, make] of [['js', jsTerminal], ['rust', rustTerminal], ['js2', jsTerminal], ['rust2', rustTerminal]]) {
    const start = performance.now();
    const t = await make(columns, rows, 16);
    t.feed(sample);
    t.render();
    await t.done();
    const report = results.timing[name] = { startupMs: Number((performance.now() - start).toFixed(1)) };
    for (const [label, work] of Object.entries(workloads)) report[label] = await time(t, work);
    if (name.startsWith('rust')) {
      const { device } = t.terminal;
      const compose = (_, texture) => { const e = device.createCommandEncoder();
        e.beginRenderPass({ colorAttachments: [{ view: texture.createView({ format: PAINT_FORMAT }), loadOp: 'load', storeOp: 'store' }] }).end(); device.queue.submit([e.finish()]); };
      report.composedOneRow = await time(t, workloads.oneRow, i => t.render(i / 60, compose));
    }
    t.dispose();
  }
  {
    const pass = ({ encoder, view }) => encoder.beginRenderPass({ colorAttachments: [{ view, loadOp: 'load', storeOp: 'store' }] }).end();
    const t = await jsTerminal(columns, rows, 16, { below: pass, above: pass });
    results.timing.js.composedOneRow = await time(t, workloads.oneRow);
    t.dispose();
  }
  const { info } = await navigator.gpu.requestAdapter();
  results.adapter = `${info.vendor} ${info.architecture}`;
  assert(gpuErrors.length === 0, `GPU errors: ${gpuErrors}`);
  return results;
}

const software = process.argv.includes('--software');
const profile = await mkdtemp(join(tmpdir(), 'terminal-engine-rust-webgpu-'));
const browser = spawn(process.env.CHROMIUM || '/usr/bin/google-chrome-stable', ['--headless=new', '--no-first-run', `--user-data-dir=${profile}`,
  '--remote-debugging-port=0', '--window-size=1100,1500', '--enable-unsafe-webgpu', '--enable-features=Vulkan',
  ...(software ? ['--use-webgpu-adapter=swiftshader', '--enable-unsafe-swiftshader', '--use-vulkan=swiftshader', '--use-angle=swiftshader'] : ['--use-angle=vulkan']),
  `http://127.0.0.1:${server.address().port}/page`], { stdio: ['ignore', 'ignore', 'pipe'] });
try {
  const endpoint = await new Promise(resolve => { let output = ''; browser.stderr.on('data', data => { output += data; const match = output.match(/ws:\/\/\S+/); if (match) resolve(match[0]); }); });
  let page;
  while (!page) page = (await (await fetch(`http://${new URL(endpoint).host}/json`)).json()).find(target => target.url.endsWith('/page'));
  const socket = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise(resolve => { socket.onopen = resolve; });
  const pending = new Map();
  const errors = [];
  socket.onmessage = ({ data }) => {
    const message = JSON.parse(data);
    if (message.id) pending.get(message.id)(message.result);
    else if (message.method === 'Runtime.consoleAPICalled' && message.params.type === 'error') errors.push(message.params.args.map(a => a.value ?? a.description).join(' '));
  };
  let id = 0;
  const send = (method, params = {}) => new Promise(resolve => { pending.set(++id, resolve); socket.send(JSON.stringify({ id, method, params })); });
  await send('Runtime.enable');
  await send('Page.enable');
  const loaded = new Promise(resolve => socket.addEventListener('message', ({ data }) => { if (JSON.parse(data).method === 'Page.loadEventFired') resolve(); }));
  await send('Page.reload');
  await loaded;
  const { result, exceptionDetails } = await send('Runtime.evaluate', { expression: `(${check})(${!software})`, awaitPromise: true, returnByValue: true });
  if (process.env.BROWSER_EVIDENCE_DIR) {
    const { data } = await send('Page.captureScreenshot', { format: 'png' });
    await writeFile(join(process.env.BROWSER_EVIDENCE_DIR, `rust-and-js${software ? '-software' : ''}.png`), Buffer.from(data, 'base64'));
  }
  if (exceptionDetails) { process.exitCode = 1; console.error(exceptionDetails.exception?.description ?? exceptionDetails.text, errors.join('\n')); }
  else console.log(JSON.stringify(result.value, null, 1).replace(/\{\s+"cpu": ([\d.]+),\s+"throughGpu": ([\d.]+)\s+\}/g, '{ "cpu": $1, "throughGpu": $2 }'));
} finally {
  browser.kill();
  await new Promise(resolve => browser.once('exit', resolve));
  server.close();
  await rm(profile, { recursive: true, force: true, maxRetries: 5 });
}
