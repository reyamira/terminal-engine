// A real shell in the page, without a server. Run `npm install` in this directory first.
import { initBashkit, Terminal } from '@everruns/bashkit-wasm';
import { mountLocalTerminal } from '../local.js';
import { createTextSurface } from '../text-surface.js';
import { createWebGpuSurface, createWebGpuTerminal, FontLoadError, JAPANESE_RANGES, WebGpuUnavailableError } from '../webgpu.js';
import init, { LiveTerminal } from '../pkg/terminal_engine_wasm.js';
import { createBashkitBackend } from './backend.js';

const element = id => document.getElementById(id);
const viewport = element('viewport');
const report = message => { element('status').textContent = message; };
const limits = { scrollbackLines: 5000, imageBytes: 32 * 1024 * 1024 };
const font = name => new URL(`../fonts/${name}`, import.meta.url);

/** A page command: `image FILE` shows a PNG from the shell's filesystem. */
function image({ argv, cwd, fs }) {
  if (!argv[0]) return { stderr: 'usage: image FILE\n', exitCode: 2 };
  const bytes = fs.readFileBytes(argv[0].startsWith('/') ? argv[0] : `${cwd}/${argv[0]}`);
  const data = btoa(Array.from(bytes, byte => String.fromCharCode(byte)).join(''));
  // Kitty accepts at most 4,096 bytes of data in each part.
  const parts = data.match(/.{1,4096}/g) ?? [];
  return `${parts.map((part, index) => `\x1b_G${index ? '' : 'a=T,f=100,q=2,'}m=${index < parts.length - 1 ? 1 : 0};${part}\x1b\\`).join('')}\n`;
}

async function samplePng() {
  const canvas = new OffscreenCanvas(200, 80);
  const context = canvas.getContext('2d');
  context.fillStyle = '#5b8dd9';
  context.fillRect(0, 0, 200, 80);
  context.fillStyle = '#fff';
  context.font = '24px sans-serif';
  context.fillText('From Bashkit', 28, 48);
  return new Uint8Array(await (await canvas.convertToBlob()).arrayBuffer());
}

let terminal;
let surface;
try {
  terminal = await createWebGpuTerminal(80, 24, limits);
  const canvas = document.createElement('canvas');
  canvas.dataset.terminalGrid = '';
  canvas.setAttribute('aria-hidden', 'true');
  surface = await createWebGpuSurface({ canvas, terminal, onError: error => report(error.message),
    fonts: [font('latin.ttf'), font('latin-bold.ttf'), { source: font('japanese.otf'), ranges: JAPANESE_RANGES }] });
  viewport.append(canvas);
} catch (error) {
  if (!(error instanceof WebGpuUnavailableError || error instanceof FontLoadError)) throw error;
  terminal?.free();
  await init();
  terminal = LiveTerminal.withOptions(80, 24, limits);
  surface = createTextSurface({ viewport, terminal });
}

await initBashkit();
const shell = new Terminal({ rows: 24, cols: 80, cwd: '/home/user',
  files: { '/home/user/notes.txt': 'Try: grep -n 日本 notes.txt | sed s/日本/Japan/\n日本語 works in the shell.\n' },
  customBuiltins: { image } });
shell.fs().writeFileBytes('/home/user/sample.png', await samplePng());
report('Try: ls, cat notes.txt, vi notes.txt, image sample.png');
const session = mountLocalTerminal(element('terminal'), { viewport, terminal, surface, backend: createBashkitBackend(shell),
  onError: report, onExit: code => report(`The shell exited with code ${code}. Reload to start again.`) });
session.focus();
window.addEventListener('pagehide', event => {
  if (event.persisted) return;
  session.dispose();
  surface.dispose();
  terminal.free();
});
// For the browser check. Applications do not need this.
window.terminalDemo = { terminal, surface, session, shell };
