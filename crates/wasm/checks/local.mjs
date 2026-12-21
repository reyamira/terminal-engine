// Run: node crates/wasm/checks/local.mjs
import assert from 'node:assert/strict';
import { mountLocalTerminal } from '../example/local.js';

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
  const terminal = {
    frames: 0, freed: false, size: [80, 24],
    feed(data) { chunks.push(data); },
    frame() { this.frames++; return JSON.stringify({ columns: this.size[0], rows: this.size[1] }); },
    resize(columns, rows) { this.size = [columns, rows]; },
    free() { this.freed = true; },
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
  t.fire(t.input, 'keydown', { key: 'F13', ctrlKey: true });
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
  t.viewport.dataset.bracketedPaste = 'true';
  t.fire(t.input, 'paste', { clipboardData: { getData: () => paste } });
  t.viewport.dataset.bracketedPaste = 'false';
  t.fire(confirm, 'click');
  assert.match(t.errors.pop(), /mode changed/);
  t.viewport.dataset.bracketedPaste = 'true';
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
