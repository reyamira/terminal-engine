// One canvas shares terminal text, Kitty images and application graphics, without a server.
import init, { LiveTerminal } from './pkg/terminal_engine_wasm.js';
import { mountLocalTerminal } from './local.js';
import { createCommandBackend } from './command-backend.js';
import { createTextSurface } from './text-surface.js';
import { FontLoadError, createWebGpuSurface, createWebGpuTerminal, JAPANESE_RANGES, PAINT_FORMAT, WebGpuUnavailableError } from './webgpu.js';

const element = id => document.getElementById(id);
const viewport = element('viewport');
// Create these with ../subset-fonts.py. The Japanese file loads when Japanese text appears.
const fonts = ['./fonts/latin.ttf', './fonts/latin-bold.ttf', { source: './fonts/japanese.otf', ranges: JAPANESE_RANGES }]
  .map(font => typeof font === 'string' ? new URL(font, import.meta.url) : { ...font, source: new URL(font.source, import.meta.url) });
const limits = { scrollbackLines: 5000, imageBytes: 32 * 1024 * 1024 };

async function samplePng() {
  const canvas = new OffscreenCanvas(240, 120);
  const context = canvas.getContext('2d');
  const gradient = context.createLinearGradient(0, 0, 240, 120);
  gradient.addColorStop(0, '#5b8dd9');
  gradient.addColorStop(1, '#e58f65');
  context.fillStyle = gradient;
  context.fillRect(0, 0, 240, 120);
  context.fillStyle = '#fff';
  context.font = '24px sans-serif';
  context.fillText('Kitty PNG', 60, 68);
  const bytes = new Uint8Array(await (await canvas.convertToBlob()).arrayBuffer());
  return btoa(String.fromCharCode(...bytes));
}

async function mail({ write, readKey, columns }) {
  const messages = ['Aoi: 夕食の写真', 'Ren: Build finished', 'Mika: 週末の予定'];
  let current = 0;
  write('\x1b[?1049h\x1b[?25l');
  try {
    for (;;) {
      write(`\x1b[H\x1b[2J\x1b[1mInbox\x1b[0m  Arrow keys move, q closes\r\n${'─'.repeat(columns)}`);
      messages.forEach((message, index) => write(`\r\n${index === current ? '\x1b[7m' : ''} ${message} \x1b[0m`));
      const key = await readKey();
      if (key === 'q') return;
      if (/^\x1b[[O]A$/.test(key)) current = Math.max(0, current - 1);
      if (/^\x1b[[O]B$/.test(key)) current = Math.min(messages.length - 1, current + 1);
    }
  } finally { write('\x1b[?25h\x1b[?1049l'); }
}

// Only the meter moves. The labels, prompt and copyable reading are ordinary output.
let meter;
function signal({ write }) {
  const labels = ['SIGNAL MONITOR', '', 'Channel    07', 'Source     local', 'State      online', '', '48 kHz   /   stereo'];
  const columns = 24;
  if (terminal.columns < columns + 22) return { stderr: 'Use at least 46 columns.\n' };
  const frame = ms => labels.map((_, y) => {
    let line = `\x1b[38;2;${234 - y * 31};${217 - y * 10};${105 + y * 21}m`;
    for (let x = 0; x < columns; x++) {
      const level = 3.5 + 2 * Math.sin(x * 0.5 + ms / 320) + 1.5 * Math.cos(x * 0.9 - ms / 190);
      line += level > labels.length - y - 1 ? '#' : ' ';
    }
    return line + '\x1b[0m';
  });
  meter?.dispose();
  write(frame(0).map((line, y) => `${line}   ${labels[y]}\r\n`).join(''));
  if (surface.animateCells && !matchMedia('(prefers-reduced-motion: reduce)').matches) {
    meter = surface.animateCells({ column: 0, row: { fromCursor: -labels.length }, columns, rows: labels.length, frame });
  }
}

// Replace this function with a call to a real browser shell.
async function execute(line, context) {
  const [command, ...args] = line.trim().split(/\s+/);
  switch (command) {
    case 'echo': return { stdout: `${args.join(' ')}\n` };
    case 'seq': return { stdout: Array.from({ length: Math.min(Number(args[0]) || 0, 10000) }, (_, i) => `${i + 1}\n`).join('') };
    case 'signal': return signal(context);
    case 'image': return { stdout: `\x1b_Ga=T,f=100,q=2;${await samplePng()}\x1b\\\n` };
    case 'mail': return mail(context);
    case 'help': return { stdout: 'echo TEXT, seq COUNT, signal, image, mail\n' };
    default: return { stderr: `\x1b[31m${command}: not found\x1b[0m\n` };
  }
}

let triangle;
function createGraphics(device) {
  const module = device.createShaderModule({ code: `
    @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
      let p = array(vec2f(0.4, -0.8), vec2f(0.9, -0.8), vec2f(0.65, 0.4));
      return vec4f(p[i], 0.0, 1.0);
    }
    @fragment fn fs() -> @location(0) vec4f { return vec4f(0.02, 0.08, 0.12, 1.0); }` });
  triangle = device.createRenderPipeline({ layout: 'auto', vertex: { module }, fragment: { module, targets: [{ format: PAINT_FORMAT }] } });
}
function drawGraphics({ encoder, view }) {
  if (!element('graphics').checked) return;
  const pass = encoder.beginRenderPass({ colorAttachments: [{ view, loadOp: 'load', storeOp: 'store' }] });
  pass.setPipeline(triangle);
  pass.draw(3);
  pass.end();
}
const scanlines = `fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32> {
  let line = 0.85 + 0.15 * step(1.0, (uv.y * effect.resolution.y) % 3.0);
  return vec4<f32>(color.rgb * line, color.a);
}`;

let terminal;
let surface;
try {
  terminal = await createWebGpuTerminal(80, 24, limits);
  const canvas = document.createElement('canvas');
  canvas.dataset.terminalGrid = '';
  canvas.setAttribute('aria-hidden', 'true');
  surface = await createWebGpuSurface({ canvas, terminal, fonts, below: drawGraphics, onDevice(device) {
      createGraphics(device);
      element('status').textContent = 'WebGPU';
    },
    onDeviceLost: () => { element('status').textContent = 'Recovering the GPU…'; },
    onError: error => { element('status').textContent = error.message; element('retry').hidden = false; } });
  element('retry').addEventListener('click', () => {
    element('retry').hidden = true;
    surface.retryFonts();
    surface.recover().then(() => { element('status').textContent = 'WebGPU'; }, error => {
      element('status').textContent = error.message;
      element('retry').hidden = false;
    });
  });
  viewport.append(canvas);
  element('graphics').addEventListener('change', () => surface.invalidate());
  element('effect').addEventListener('change', event => surface.setEffects(event.target.checked ? [scanlines] : []));
} catch (error) {
  if (!(error instanceof WebGpuUnavailableError || error instanceof FontLoadError)) throw error;
  // The small module is enough without a GPU.
  terminal?.free();
  await init();
  terminal = LiveTerminal.withOptions(80, 24, limits);
  surface = createTextSurface({ viewport, terminal });
  element('status').textContent = `Text only: ${error.message}`;
  element('graphics').disabled = element('effect').disabled = true;
}
const backend = createCommandBackend({ execute, greeting: 'Type help for commands. 日本語も表示できます。\n' });
const session = mountLocalTerminal(element('terminal'), { viewport, terminal, surface, backend,
  onError: message => { element('status').textContent = message; } });
session.focus();
window.addEventListener('pagehide', event => {
  if (event.persisted) return;
  session.dispose();
  surface.dispose();
  terminal.free();
});
// For the browser check. Applications do not need this.
window.terminalDemo = { terminal, surface, session, backend };
