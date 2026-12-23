// Run: node crates/wasm/checks/input.mjs
import assert from 'node:assert/strict';
import { bindInput } from '../example/input.js';

class Element extends EventTarget {
  constructor(document) {
    super();
    this.ownerDocument = document;
    this.dataset = {};
    this.value = '';
    this.textContent = '';
    this.selectionStart = this.selectionEnd = 0;
    this.captured = new Set();
    this.open = false;
    this.disabled = false;
  }
  before(node) { this.note = node; }
  remove() { this.removed = true; }
  focus() { this.ownerDocument.activeElement = this; }
  showModal() { this.open = true; }
  close() { this.open = false; this.dispatchEvent(new Event('close')); }
  querySelector() { return this.grid; }
  getBoundingClientRect() { return { left: 10, top: 20, width: 800, height: 480 }; }
  setPointerCapture(id) { this.captured.add(id); }
  hasPointerCapture(id) { return this.captured.has(id); }
  releasePointerCapture(id) { this.captured.delete(id); }
}
function setup(limits = {}) {
  let selection = '';
  let write = true;
  const document = { getSelection: () => ({ toString: () => selection }) };
  document.createElement = () => new Element(document);
  const ids = Object.fromEntries(['input', 'terminal', 'paste', 'pasteText', 'confirmPaste', 'cancelPaste']
    .map(id => [id, new Element(document)]));
  document.getElementById = id => ids[id];
  ids.terminal.dataset = { columns: '80', rows: '24', mouseTracking: 'none', bracketedPaste: 'false' };
  ids.terminal.grid = new Element(document);
  const controller = new AbortController();
  const sent = [];
  const dispose = bindInput({ ...ids, send: payload => sent.push(payload), signal: controller.signal, canWrite: () => write,
    pasteControls: { dialog: ids.paste, preview: ids.pasteText, confirm: ids.confirmPaste, cancel: ids.cancelPaste }, limits });
  const fire = (target, name, props = {}) => {
    const event = new Event(name, { cancelable: true });
    Object.assign(event, { key: '', code: '', button: 0, pointerId: 1, pointerType: 'mouse',
      clientX: 125, clientY: 55, deltaMode: 1, deltaX: 0, deltaY: 0, ...props });
    target.dispatchEvent(event);
    return event;
  };
  return { ...ids, document, sent, fire, controller, dispose,
    select: value => { selection = value; }, writer: value => { write = value; } };
}

{
  const t = setup();
  assert(t.fire(t.input, 'keydown', { code: 'ArrowUp', key: 'ArrowUp' }).defaultPrevented);
  assert.deepEqual(t.sent[0], { type: 'input', kind: 'key', code: 'ArrowUp', key: 'ArrowUp',
    action: 'press', modifiers: 0, consumed_modifiers: 0, text: '' });
  t.fire(t.input, 'keyup', { code: 'ArrowUp', key: 'ArrowUp' });
  assert.equal(t.sent[1].action, 'release');
  t.fire(t.input, 'keydown', { code: 'KeyC', key: 'c', ctrlKey: true });
  assert.equal(t.sent.at(-1).modifiers, 2, 'Ctrl+C reaches PTY when there is no selection');
  t.select('selected output');
  const count = t.sent.length;
  assert(!t.fire(t.input, 'keydown', { code: 'KeyC', key: 'c', ctrlKey: true }).defaultPrevented);
  t.fire(t.terminal, 'click');
  assert.notEqual(t.document.activeElement, t.input, 'click does not discard output selection');
  assert.equal(t.sent.length, count);
  t.select('');
  t.fire(t.terminal, 'click');
  assert.equal(t.document.activeElement, t.input);
  t.writer(false);
  t.fire(t.input, 'keydown', { code: 'Enter', key: 'Enter' });
  t.fire(t.input, 'input', { data: 'accidental', inputType: 'insertText' });
  assert.equal(t.sent.length, count, 'read-only input never reaches PTY');
  t.fire(t.terminal, 'wheel', { deltaY: -3 });
  assert.deepEqual(t.sent.at(-1), { type: 'scroll', lines: 3 }, 'observer scroll remains local');
  t.fire(t.terminal, 'keydown', { key: 'Home', shiftKey: true });
  assert.deepEqual(t.sent.at(-1), { type: 'scroll', lines: 10000 });
  t.fire(t.terminal, 'keydown', { key: 'End', shiftKey: true });
  assert.deepEqual(t.sent.at(-1), { type: 'scroll', lines: -10000 });
  t.dispose();
}

for (const axis of ['deltaY', 'deltaX']) {
  for (const direction of [1, -1]) {
    const t = setup();
    t.terminal.grid.getBoundingClientRect = () => ({ height: 24 * 21 });
    const pixels = delta => t.fire(t.terminal, 'wheel', { deltaMode: 0, [axis]: delta * direction });
    pixels(3200);
    pixels(-160);
    assert.deepEqual(t.sent.map(event => event.lines), [-24 * direction, 7 * direction],
      `${axis}: oversized gestures reverse immediately`);
    t.dispose();
  }
}

{
  const t = setup();
  const wheel = (deltaY, deltaX) => t.fire(t.terminal, 'wheel', { deltaY, deltaX });
  wheel(2, 0);
  wheel(0, -3);
  assert.deepEqual(t.sent.splice(0), [{ type: 'scroll', lines: -2 }, { type: 'scroll', lines: 3 }]);
  t.terminal.dataset.mouseTracking = 'any';
  wheel(-50.5, 60.25);
  assert.deepEqual(t.sent.splice(0).map(event => event.button),
    [...Array(24).fill('wheel_up'), ...Array(24).fill('wheel_right')], 'each axis bounds mouse reports');
  wheel(-0.25, 0.5);
  assert.equal(t.sent.length, 0);
  wheel(-0.25, 0.25);
  wheel(1, -1);
  assert.deepEqual(t.sent.map(event => event.button), ['wheel_up', 'wheel_right', 'wheel_down', 'wheel_left'],
    'fractional remainders accumulate independently and whole lines do not carry over');
  t.dispose();
}

{
  const t = setup();
  t.fire(t.input, 'compositionstart');
  t.fire(t.input, 'keydown', { key: 'Process', code: 'KeyA', keyCode: 229 });
  t.fire(t.input, 'input', { data: 'に', isComposing: true, inputType: 'insertCompositionText' });
  assert.equal(t.sent.length, 0, 'preedit is not PTY input');
  t.fire(t.input, 'compositionend', { data: '日本' });
  t.fire(t.input, 'input', { data: '日本', inputType: 'insertText' });
  assert.deepEqual(t.sent, [{ type: 'input', kind: 'text', text: '日本' }], 'composition commits exactly once');
  t.fire(t.input, 'input', { data: '😀', inputType: 'insertText' });
  assert.equal(t.sent.at(-1).text, '😀', 'mobile input commits Unicode text');
  t.dispose();
}

{
  const t = setup();
  const pasted = '<script>not markup</script>\nrun-command\n';
  t.fire(t.input, 'paste', { clipboardData: { getData: () => pasted } });
  assert(t.paste.open);
  assert.equal(t.pasteText.textContent, pasted);
  assert.match(t.pasteText.note.textContent, /newlines can run commands/);
  assert.equal(t.sent.length, 0, 'paste requires explicit review');
  t.fire(t.cancelPaste, 'click');
  assert.equal(t.sent.length, 0, 'cancelled paste never sends');
  t.terminal.dataset.bracketedPaste = 'true';
  t.fire(t.input, 'paste', { clipboardData: { getData: () => pasted } });
  t.fire(t.confirmPaste, 'click');
  assert.deepEqual(t.sent, [{ type: 'input', kind: 'paste', text: pasted, reviewed_bracketed: true }]);
  assert(!t.paste.open);
  t.fire(t.input, 'paste', { clipboardData: { getData: () => 'x'.repeat(65537) } });
  assert(t.confirmPaste.disabled);
  t.fire(t.confirmPaste, 'click');
  assert.equal(t.sent.length, 1, 'oversized paste never sends');
  t.fire(t.input, 'paste', { clipboardData: { getData: () => 'stale' } });
  t.controller.abort();
  assert(!t.paste.open, 'disconnect closes review dialog');
  assert.equal(t.pasteText.textContent, '', 'disconnect clears pending private paste');
  t.fire(t.confirmPaste, 'click');
  t.fire(t.input, 'keydown', { code: 'Enter', key: 'Enter' });
  assert.equal(t.sent.length, 1, 'aborted binding cannot send');
}

for (const bracketed of [false, true]) {
  const t = setup({ maxInputBytes: bracketed ? 23 : 11 });
  t.terminal.dataset.bracketedPaste = String(bracketed);
  t.fire(t.input, 'paste', { clipboardData: { getData: () => 'a\r\nb\rc\nd\r\n\r\ne' } });
  assert.equal(t.pasteText.textContent, 'a\nb\nc\nd\n\ne', 'the review shows one break for each CRLF, CR or LF');
  t.fire(t.confirmPaste, 'click');
  assert.deepEqual(t.sent, [{ type: 'input', kind: 'paste', text: 'a\nb\nc\nd\n\ne', reviewed_bracketed: bracketed }],
    'the reviewed text is sent, and only its size counts');
  t.dispose();
}

{
  const t = setup();
  assert(!t.fire(t.terminal, 'pointerdown').defaultPrevented, 'normal output remains selectable');
  assert.equal(t.sent.length, 0);
  t.terminal.dataset.mouseTracking = 'any';
  t.fire(t.terminal, 'pointerdown');
  assert.deepEqual(t.sent[0], { type: 'input', kind: 'mouse', action: 'press', button: 'left',
    column: 11, row: 1, column_fraction: 0.5, row_fraction: 0.75, modifiers: 0 });
  t.fire(t.terminal, 'pointerup', { shiftKey: true });
  assert.equal(t.sent.at(-1).action, 'release', 'Shift cannot strand a pressed mouse button');
  const count = t.sent.length;
  assert(!t.fire(t.terminal, 'pointerdown', { shiftKey: true }).defaultPrevented);
  assert.equal(t.sent.length, count, 'Shift preserves host selection');
  t.fire(t.terminal, 'pointermove');
  assert.equal(t.sent.at(-1).button, 'none', 'any-motion mode reports hover');
  t.fire(t.terminal, 'wheel', { deltaY: -1 });
  assert.equal(t.sent.at(-1).button, 'wheel_up', 'wheel intent uses native mouse encoding');
  t.fire(t.terminal, 'wheel', { deltaY: 2, shiftKey: true });
  assert.deepEqual(t.sent.at(-1), { type: 'scroll', lines: -2 });
  const beforeDrop = t.sent.length;
  assert(t.fire(t.input, 'drop').defaultPrevented);
  t.fire(t.input, 'input', { data: 'dropped', inputType: 'insertFromDrop' });
  assert.equal(t.sent.length, beforeDrop, 'drop cannot bypass paste review');
  t.dispose();
}
{
  const t = setup({ maxInputBytes: 16 });
  t.fire(t.input, 'input', { data: '日本語日本語', inputType: 'insertText' });
  assert.equal(t.sent.length, 0, 'text respects the configured UTF-8 byte limit');
  t.fire(t.input, 'input', { data: '日本', inputType: 'insertText' });
  assert.equal(t.sent.at(-1).text, '日本');
  t.terminal.dataset.bracketedPaste = 'true';
  t.fire(t.input, 'paste', { clipboardData: { getData: () => '日本' } });
  assert(t.confirmPaste.disabled, 'review includes bracketed-paste wrapper bytes');
  t.fire(t.confirmPaste, 'click');
  assert.equal(t.sent.length, 1);
  t.fire(t.input, 'paste', { clipboardData: { getData: () => '😀' } });
  assert(!t.confirmPaste.disabled, 'exact encoded-byte limit is accepted');
  t.fire(t.confirmPaste, 'click');
  assert.equal(t.sent.at(-1).text, '😀');
  t.dispose();
}
console.log('Browser input checks passed');
