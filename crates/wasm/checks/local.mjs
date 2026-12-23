// Run after build.sh: node crates/wasm/checks/local.mjs
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { mountLocalTerminal } from '../example/local.js';
import * as base from '../example/pkg/terminal_engine_wasm.js';
import * as webgpu from '../example/pkg-webgpu/terminal_engine_webgpu.js';

await base.default({ module_or_path: await readFile(new URL('../example/pkg/terminal_engine_wasm_bg.wasm', import.meta.url)) });
await webgpu.default({ module_or_path: await readFile(new URL('../example/pkg-webgpu/terminal_engine_webgpu_bg.wasm', import.meta.url)) });
const { LiveTerminal } = base;
const utf8 = text => new TextEncoder().encode(text);

// Both modules must encode input with the modes that the program selected.
for (const [name, module] of Object.entries({ base, webgpu })) {
  const encode = (modes, run) => {
    const terminal = module.LiveTerminal.withOptions(80, 24, { cellWidth: 10, cellHeight: 20 });
    terminal.feed(utf8(modes));
    const encoded = run(terminal);
    terminal.free();
    return encoded;
  };
  const key = (modes, code, value, modifiers = 0, action = 'press') => encode(modes, terminal =>
    terminal.encodeKey(code, value, action, modifiers, value.length === 1 ? modifiers & 1 : 0, value.length === 1 && action !== 'release' ? value : ''));
  const kitty = '\x1b[>3u';
  for (const [expected, ...event] of [
    ['\x1b[A', '', 'ArrowUp', 'ArrowUp'],
    ['\x1bOA', '\x1b[?1h', 'ArrowUp', 'ArrowUp'],
    ['\x1bOA', '\x1b[?1h', 'Numpad8', 'ArrowUp'],
    ['8', '', 'Numpad8', '8'],
    ['\r', '', 'NumpadEnter', 'Enter'],
    ['\x1b', '', 'CapsLock', 'Escape'],
    ['\x0f', '', 'KeyS', 'o', 2],
    ['\x03', '', 'KeyC', 'C', 2],
    ['A', '', 'KeyA', 'A', 1],
    ['', '', 'KeyA', 'a', 0, 'release'],
    ['\x1b[99;5u', kitty, 'KeyC', 'c', 2],
    ['\x1b[99;6u', kitty, 'KeyC', 'C', 3],
    ['\x1b[99;5:3u', kitty, 'KeyC', 'c', 2, 'release'],
    ['日本', kitty, '', '日本'],
  ]) {
    const [modes, code, value] = event;
    const encoded = value === '日本' ? encode(modes, terminal => terminal.encodeKey('', '', 'press', 0, 0, value)) : key(...event);
    assert.equal(encoded, expected, `${name}: ${JSON.stringify([modes, code, value, ...event.slice(3)])}`);
  }

  const mouse = (modes, ...events) => encode(modes, terminal => events.map(([action, button, column, modifiers = 0, fraction = 0]) =>
    terminal.encodeMouse(action, button, column, 4, fraction, 0, modifiers)));
  const sgr = '\x1b[?1003h\x1b[?1006h';
  assert.deepEqual(mouse(sgr, ['press', 'left', 2], ['move', 'left', 2], ['move', 'left', 3, 2], ['release', 'left', 3], ['move', 'none', 5]),
    ['\x1b[<0;3;5M', '', '\x1b[<48;4;5M', '\x1b[<0;4;5m', '\x1b[<35;6;5M'], `${name}: a drag reports each cell once`);
  assert.deepEqual(mouse(sgr, ['press', 'wheel_up', 0], ['press', 'wheel_right', 500]), ['\x1b[<64;1;5M', '\x1b[<67;80;5M'], name);
  assert.deepEqual(mouse('\x1b[?1002h\x1b[?1016h', ['press', 'left', 2, 0, 0.5]), ['\x1b[<0;25;80M'], `${name}: pixel coordinates`);
  assert.deepEqual(mouse('\x1b[?9h\x1b[?1006h', ['press', 'left', 2], ['release', 'left', 2]), ['\x1b[<0;3;5M', ''], `${name}: X10 mode`);
  assert.deepEqual(mouse('\x1b[?1000h', ['press', 'left', 2]), [''], `${name}: reports that are not text`);
  assert.deepEqual(mouse('', ['press', 'left', 2]), [''], `${name}: no tracking`);

  encode('\x1b[?2004h', terminal => {
    assert.equal(terminal.bracketedPaste, true, name);
    assert.throws(() => terminal.encodePaste('text', false), /paste mode changed/, name);
    assert.equal(terminal.encodePaste('日本\nb', true), '\x1b[200~日本\nb\x1b[201~', name);
    assert(!terminal.encodePaste('\x1b[201~x', true).slice(1, -6).includes('\x1b'), `${name}: a paste cannot end its own frame`);
    terminal.feed(utf8('\x1b[?2004l'));
    const long = '日本\n'.repeat(5000);
    assert.equal(terminal.encodePaste(long, false), long.replaceAll('\n', '\r'), name);
    assert.throws(() => terminal.encodeKey('', '', 'press', 0, 0, '\x1b'), /must not contain/, name);
  });
}

class Element extends EventTarget {
  constructor(document, tag) {
    super();
    Object.assign(this, { ownerDocument: document, tagName: tag.toUpperCase(), children: [],
      parentElement: null, dataset: {}, style: {}, attributes: {}, value: '', textContent: '',
      selectionStart: 0, selectionEnd: 0, open: false, disabled: false });
  }
  append(...children) {
    for (const child of children) { child.parentElement = this; this.children.push(child); }
  }
  before(node) {
    node.parentElement = this.parentElement;
    this.parentElement.children.splice(this.parentElement.children.indexOf(this), 0, node);
  }
  remove() {
    if (!this.parentElement) return;
    this.parentElement.children.splice(this.parentElement.children.indexOf(this), 1);
    this.parentElement = null;
  }
  contains(node) { return node === this || this.children.some(child => child.contains(node)); }
  setAttribute(name, value) { this.attributes[name] = value; }
  focus(options) { this.ownerDocument.activeElement = this; this.focusOptions = options; }
  showModal() { this.open = true; }
  close() { this.open = false; this.dispatchEvent(new Event('close')); }
  querySelector() { return null; }
}

function setup(mount = true) {
  const paints = new Map();
  let nextPaint = 0;
  const document = { getSelection: () => ({ toString: () => '' }), activeElement: null };
  document.createElement = tag => new Element(document, tag);
  document.defaultView = {
    requestAnimationFrame(callback) { paints.set(++nextPaint, callback); return nextPaint; },
    cancelAnimationFrame(id) { paints.delete(id); },
  };
  const root = document.createElement('div');
  const viewport = document.createElement('div');
  root.append(viewport);
  const chunks = [];
  const sent = [];
  const frames = [];
  const exits = [];
  const errors = [];
  const vt = new LiveTerminal(80, 24);
  const terminal = {
    frames: 0, freed: false, size: [80, 24],
    feed(data) { chunks.push(data); vt.feed(data); },
    frame() { this.frames++; return JSON.stringify({ columns: this.size[0], rows: this.size[1] }); },
    resize(columns, rows) { this.size = [columns, rows]; },
    free() { this.freed = true; },
    get bracketedPaste() { return vt.bracketedPaste; },
    encodeKey: (...event) => vt.encodeKey(...event),
    encodeMouse: (...event) => vt.encodeMouse(...event),
    encodePaste: (...paste) => vt.encodePaste(...paste),
  };
  const backend = {
    disposed: 0, sizes: [],
    start(events) { this.events = events; },
    send(data) { sent.push(data); },
    resize(columns, rows) { this.sizes.push([columns, rows]); },
    dispose() { this.disposed++; },
  };
  const options = { viewport, terminal, backend, onFrame: frame => frames.push(frame),
    onExit: code => exits.push(code), onError: message => errors.push(message) };
  const binding = mount ? mountLocalTerminal(root, options) : null;
  const input = root.children.find(child => child.tagName === 'TEXTAREA');
  const dialog = root.children.find(child => child.tagName === 'DIALOG');
  const fire = (target, type, props = {}) => {
    const event = new Event(type, { cancelable: true });
    Object.assign(event, { key: '', code: '', button: 0, ...props });
    target.dispatchEvent(event);
    return event;
  };
  return { root, viewport, document, terminal, backend, options, binding, input, dialog,
    chunks, sent, frames, exits, errors, paints, fire,
    paint() {
      const callbacks = [...paints.values()];
      paints.clear();
      for (const callback of callbacks) callback(0);
    },
  };
}

{
  const t = setup();
  assert.equal(t.document.activeElement, null, 'mount does not move page focus');
  assert(!t.viewport.contains(t.input), 'input is outside the clickable output');
  assert.match(t.input.attributes['aria-label'], /Shift\+Tab/);
  t.binding.focus();
  assert.equal(t.document.activeElement, t.input);
  assert.deepEqual(t.input.focusOptions, { preventScroll: true });
  assert(!t.fire(t.input, 'keydown', { key: 'Tab', shiftKey: true }).defaultPrevented,
    'Shift+Tab retains native focus traversal');
  assert(!t.fire(t.viewport, 'wheel', { deltaY: 4 }).defaultPrevented, 'wheel retains page scrolling');
  assert(!t.fire(t.input, 'keydown', { key: 'PageUp', shiftKey: true }).defaultPrevented,
    'Shift+PageUp retains native scrolling');
  assert.deepEqual(t.sent, []);
  t.binding.dispose();
}

{
  const t = setup();
  const keys = [
    [{ key: 'ArrowUp', ctrlKey: true }, '\x1b[1;5A'],
    [{ key: 'ArrowLeft', ctrlKey: true, shiftKey: true }, '\x1b[1;6D'],
    [{ key: 'ArrowRight', altKey: true }, '\x1b[1;3C'],
    [{ key: 'x', altKey: true }, '\x1bx'],
    [{ key: 'c', ctrlKey: true }, '\x03'],
    [{ key: 'l', ctrlKey: true }, '\x0c'],
    [{ key: ' ', ctrlKey: true }, '\0'],
    [{ key: 'Enter' }, '\r'],
    [{ key: 'Backspace' }, '\x7f'],
    [{ key: 'Backspace', ctrlKey: true }, '\x08'],
    [{ key: 'Escape' }, '\x1b'],
    [{ key: 'Tab' }, '\t'],
    [{ key: 'F4' }, '\x1bOS'],
    [{ key: 'F12', ctrlKey: true }, '\x1b[24;5~'],
    [{ key: 'ñ', ctrlKey: true, altKey: true, getModifierState: name => name === 'AltGraph' }, 'ñ'],
  ];
  for (const [props] of keys) {
    t.fire(t.input, 'keydown', props);
    t.fire(t.input, 'keyup', props);
  }
  t.fire(t.input, 'keydown', { key: 'LaunchMail', code: 'LaunchMail' });
  assert.deepEqual(t.sent, keys.map(([, data]) => data), 'VT keys encode once; releases and unknown keys do not send');
  t.fire(t.input, 'compositionstart');
  t.fire(t.input, 'input', { data: 'に', isComposing: true });
  t.fire(t.input, 'compositionend', { data: '日本' });
  t.fire(t.input, 'input', { data: '日本', inputType: 'insertText' });
  assert.deepEqual(t.sent.slice(keys.length), ['日本'], 'IME preedit stays private and commit sends exactly once');
  t.binding.dispose();
}

{
  const t = setup();
  const [note, preview, cancel, confirm] = t.dialog.children;
  const paste = 'echo "<script>text, not markup</script>"\n';
  t.fire(t.input, 'paste', { clipboardData: { getData: () => paste } });
  assert(t.dialog.open);
  assert.equal(preview.textContent, paste);
  assert.match(note.textContent, /newlines can run commands/);
  assert.deepEqual(t.sent, [], 'pasting never sends before review');
  t.fire(cancel, 'click');
  assert.deepEqual(t.sent, []);
  t.backend.events.write(utf8('\x1b[?2004h'));
  t.fire(t.input, 'paste', { clipboardData: { getData: () => paste } });
  t.backend.events.write(utf8('\x1b[?2004l'));
  t.fire(confirm, 'click');
  assert.match(t.errors.pop(), /mode changed/);
  t.fire(t.input, 'paste', { clipboardData: { getData: () => paste } });
  t.fire(confirm, 'click');
  assert.deepEqual(t.sent.splice(0), [paste.replace('\n', '\r')], 'an unbracketed line ends as if typed');
  const breaks = 'a\r\nb\rc\nd\r\n\r\ne';
  t.fire(t.input, 'paste', { clipboardData: { getData: () => breaks } });
  t.fire(confirm, 'click');
  assert.deepEqual(t.sent.splice(0), ['a\rb\rc\rd\r\re'], 'each CRLF, CR or LF is one Return');
  t.backend.events.write(utf8('\x1b[?2004h'));
  t.fire(t.input, 'paste', { clipboardData: { getData: () => breaks } });
  t.fire(confirm, 'click');
  assert.deepEqual(t.sent.splice(0), ['\x1b[200~a\nb\nc\nd\n\ne\x1b[201~'], 'brackets keep each line break as one LF');
  t.fire(t.input, 'paste', { clipboardData: { getData: () => '\x1b[201~echo unsafe\n' } });
  t.fire(confirm, 'click');
  assert.match(t.errors.pop(), /control characters/);
  assert.deepEqual(t.sent, [], 'stale approval and embedded paste terminators never reach the backend');
  t.fire(t.input, 'paste', { clipboardData: { getData: () => paste } });
  t.fire(confirm, 'click');
  assert.deepEqual(t.sent, [`\x1b[200~${paste}\x1b[201~`]);
  t.fire(t.input, 'paste', { clipboardData: { getData: () => 'private pending paste' } });
  t.binding.dispose();
  assert(!t.dialog.open);
  assert.equal(preview.textContent, '', 'dispose clears pending private paste');
  t.fire(confirm, 'click');
  assert.equal(t.sent.length, 1, 'disposed paste controls cannot send');
}

{
  const t = setup();
  t.paint();
  assert.equal(t.frames.length, 1);
  const storage = new Uint8Array(2 * 65536 + 8);
  const output = storage.subarray(5);
  t.backend.events.write(output);
  assert.deepEqual(t.chunks.map(chunk => chunk.byteLength), [65536, 65536, 3]);
  assert(t.chunks.every(chunk => chunk.buffer === storage.buffer), 'chunking never copies output bytes');
  assert.deepEqual(t.chunks.map(chunk => chunk.byteOffset), [5, 65541, 131077]);
  const exactChunk = new Uint8Array(65536);
  t.backend.events.write(exactChunk);
  assert.equal(t.chunks.at(-1), exactChunk, 'an already bounded chunk needs no extra view');
  t.binding.resize(100, 30);
  assert.deepEqual(t.terminal.size, [100, 30]);
  assert.deepEqual(t.backend.sizes, [[100, 30]]);
  assert.equal(t.terminal.frames, 1, 'output and resize do not compute frames before paint');
  t.paint();
  assert.equal(t.terminal.frames, 2, 'output and resize coalesce into one frame');
  assert.equal(t.frames.at(-1), '{"columns":100,"rows":30}');
  t.backend.events.error('backend report');
  assert.deepEqual(t.errors, ['backend report']);
  t.backend.events.write(new Uint8Array([1]));
  t.backend.events.exit(7);
  t.backend.events.exit(8);
  t.backend.events.write(new Uint8Array([2]));
  t.fire(t.input, 'keydown', { key: 'x' });
  t.binding.resize(120, 40);
  assert.deepEqual(t.exits, [7]);
  assert(t.input.disabled);
  assert.equal(t.chunks.length, 5, 'exit prevents late output');
  assert.deepEqual(t.sent, [], 'exit prevents late input');
  assert.deepEqual(t.backend.sizes, [[100, 30]], 'exit prevents late resize');
  t.paint();
  assert.equal(t.frames.length, 3, 'exit retains the pending final output frame');
  t.binding.dispose();
  t.binding.dispose();
  assert.equal(t.backend.disposed, 1);
  assert(!t.terminal.freed, 'the caller retains terminal ownership');
  assert.deepEqual(t.root.children, [t.viewport]);
}

{
  const t = setup();
  t.backend.events.write(new Uint8Array([1]));
  t.binding.dispose();
  t.backend.events.write(new Uint8Array([2]));
  t.backend.events.exit(0);
  t.backend.events.error('late error');
  t.paint();
  assert.deepEqual(t.frames, [], 'dispose cancels pending frames');
  assert.equal(t.chunks.length, 1, 'dispose ignores late output');
  assert.deepEqual(t.exits, []);
  assert.deepEqual(t.errors, []);
}

{
  const t = setup(false);
  assert.throws(() => mountLocalTerminal(t.root, { ...t.options, viewport: t.root }), /separate element/);
  assert.deepEqual(t.root.children, [t.viewport], 'invalid viewport does not create controls');
  t.backend.start = () => { throw new Error('startup failed'); };
  assert.throws(() => mountLocalTerminal(t.root, t.options), /startup failed/);
  assert.deepEqual(t.root.children, [t.viewport], 'failed startup removes controls');
  assert.equal(t.backend.disposed, 1, 'failed startup releases the backend');
  assert(!t.terminal.freed);
  assert.equal(t.paints.size, 0);
}
console.log('Local terminal checks passed');
