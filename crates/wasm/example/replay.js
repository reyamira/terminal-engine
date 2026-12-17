import init, { Replay } from './pkg/terminal_engine_wasm.js';

const elements = Object.fromEntries(['source', 'file', 'load', 'status', 'play', 'reset', 'seek', 'time', 'terminal', 'text']
  .map(id => [id, document.getElementById(id)]));
const context = elements.terminal.getContext('2d');
const maxFileBytes = 8 * 1024 * 1024;
let replay;
let animation;
let startTime = 0;
let startPosition = 0;
let active = true;
let ready = false;
let fileRead = 0;
let loadedSource;

const sample = [
  { version: 2, width: 64, height: 10 },
  [0, 'o', '\u001b[1;36mTerminal Engine · WebAssembly\u001b[0m\r\n'],
  [0.25, 'o', 'Ghostty VT parser, no shell or PTY.\r\n'],
  [0.5, 'o', '\u001b[38;2;255;180;70mUnicode: café 世界 👋\u001b[0m\r\n'],
  [0.75, 'o', '\u001b[4mReplay supports seeking and resize.\u001b[0m\r\n'],
  [1, 'o', 'Progress: 0%'],
  [1.5, 'o', '\r\u001b[2KProgress: 50%'],
  [2, 'r', '64x12'],
  [2.25, 'o', '\r\u001b[2K\u001b[32mProgress: 100%\u001b[0m\r\nDone.'],
  [2.5, 'x', '0'],
].map(line => JSON.stringify(line)).join('\n');

function stop() {
  cancelAnimationFrame(animation);
  animation = undefined;
  elements.play.textContent = 'Play';
}

function color(rgb) { return `rgb(${rgb.join(',')})`; }

function draw(frame) {
  const width = 10;
  const height = 20;
  const ratio = Math.min(devicePixelRatio || 1, 2);
  const canvas = elements.terminal;
  const pixelWidth = Math.ceil(frame.columns * width * ratio);
  const pixelHeight = Math.ceil(frame.rows * height * ratio);
  if (canvas.width !== pixelWidth || canvas.height !== pixelHeight) {
    canvas.width = pixelWidth;
    canvas.height = pixelHeight;
    canvas.style.width = `${frame.columns * width}px`;
    canvas.style.height = `${frame.rows * height}px`;
  }
  context.setTransform(ratio, 0, 0, ratio, 0, 0);
  // Draw backgrounds first so a wide glyph survives the following spacer cell.
  frame.cells.forEach((row, y) => row.forEach((cell, x) => {
    const inverse = Boolean(cell.flags & 16);
    context.fillStyle = color(inverse ? cell.foreground : cell.background);
    context.fillRect(x * width, y * height, width, height);
  }));
  frame.cells.forEach((row, y) => row.forEach((cell, x) => {
    if (!cell.width || (cell.flags & 32)) return;
    context.save();
    context.beginPath();
    context.rect(x * width, y * height, cell.width * width, height);
    context.clip();
    const inverse = Boolean(cell.flags & 16);
    context.fillStyle = color(inverse ? cell.background : cell.foreground);
    context.globalAlpha = cell.flags & 4 ? 0.5 : 1;
    context.font = `${cell.flags & 2 ? 'italic ' : ''}${cell.flags & 1 ? 'bold ' : ''}16px monospace`;
    context.textBaseline = 'alphabetic';
    context.fillText(cell.text, x * width, y * height + 16, cell.width * width);
    if ((cell.flags >> 8) & 7) context.fillRect(x * width, y * height + 18, cell.width * width, 1);
    if (cell.flags & 64) context.fillRect(x * width, y * height + 10, cell.width * width, 1);
    if (cell.flags & 128) context.fillRect(x * width, y * height + 1, cell.width * width, 1);
    context.restore();
  }));
  if (frame.cursor) {
    context.strokeStyle = '#dce8fa';
    context.strokeRect(frame.cursor[0] * width + 0.5, frame.cursor[1] * height + 0.5, width - 1, height - 1);
  }
  elements.text.textContent = frame.cells.map(row => row.map(cell => cell.width ? cell.text || ' ' : '').join('').trimEnd()).join('\n');
  elements.seek.value = frame.position_ms;
  elements.time.value = `${Math.round(frame.position_ms)} / ${Math.round(replay.durationMs)} ms`;
  elements.status.textContent = `${frame.columns} × ${frame.rows}${frame.exit_code === null ? '' : ` · Exit ${frame.exit_code}`}`;
}

function seek(position) {
  try { draw(JSON.parse(replay.seek(position))); return true; }
  catch (error) { stop(); elements.status.textContent = error.message; return false; }
}

function load() {
  if (!active || !ready) return;
  fileRead++;
  stop();
  try {
    const source = elements.source.value;
    // UTF-8 needs at least one byte per UTF-16 code unit. Avoid encoding huge pastes.
    if (source.length > maxFileBytes || new TextEncoder().encode(source).length > maxFileBytes) throw new Error('Recording file limit exceeded');
    let isCast = false;
    try { isCast = JSON.parse(source.trimStart().split('\n', 1)[0]).version === 2; }
    catch { /* Pretty-printed portable JSON is parsed by the Rust importer. */ }
    const next = isCast ? Replay.fromAsciicast(source) : Replay.fromPortableJson(source);
    replay?.free();
    replay = next;
    loadedSource = source;
    elements.seek.max = replay.durationMs;
    for (const id of ['play', 'reset', 'seek']) elements[id].disabled = false;
    seek(0);
  } catch (error) { elements.status.textContent = error.message; }
}

elements.load.addEventListener('click', load);
elements.source.addEventListener('input', () => { fileRead++; });
elements.file.addEventListener('change', async () => {
  const request = ++fileRead;
  const file = elements.file.files[0];
  if (!file) return;
  if (file.size > maxFileBytes) { elements.status.textContent = 'Recording file limit exceeded'; return; }
  try {
    const source = await file.text();
    if (!active || request !== fileRead) return;
    elements.source.value = source;
    load();
  } catch (error) {
    if (active && request === fileRead) elements.status.textContent = error.message;
  }
});
elements.seek.addEventListener('input', () => { stop(); seek(Number(elements.seek.value)); });
elements.reset.addEventListener('click', () => { stop(); seek(0); });
elements.play.addEventListener('click', () => {
  if (animation !== undefined) { stop(); return; }
  startPosition = Number(elements.seek.value);
  if (startPosition >= replay.durationMs) startPosition = 0;
  startTime = performance.now();
  elements.play.textContent = 'Pause';
  const tick = now => {
    const position = Math.min(startPosition + now - startTime, replay.durationMs);
    if (!seek(position)) return;
    if (position >= replay.durationMs) stop();
    else animation = requestAnimationFrame(tick);
  };
  animation = requestAnimationFrame(tick);
});
window.addEventListener('pagehide', () => {
  active = false;
  fileRead++;
  stop();
  replay?.free();
  replay = undefined;
  for (const id of ['play', 'reset', 'seek']) elements[id].disabled = true;
});
window.addEventListener('pageshow', () => {
  active = true;
  if (ready && !replay) {
    // Restore the loaded recording, not an invalid draft left in the text area.
    const draft = elements.source.value;
    elements.source.value = loadedSource ?? draft;
    load();
    elements.source.value = draft;
  }
});
try {
  await init();
  ready = true;
  elements.source.value = sample;
  for (const id of ['source', 'file', 'load']) elements[id].disabled = false;
  load();
} catch (error) { elements.status.textContent = `WebAssembly failed: ${error.message}`; }
