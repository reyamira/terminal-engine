const DEFAULT_INPUT_BYTES = 16 * 1024;
const modifierBits = event => (event.shiftKey ? 1 : 0) | (event.ctrlKey ? 2 : 0)
  | (event.altKey ? 4 : 0) | (event.metaKey ? 8 : 0);
// Windows reports AltGr as Control and Alt. Neither belongs to the character that AltGr types.
const keyModifiers = (event, printable) => modifierBits(event)
  & (printable && event.getModifierState?.('AltGraph') ? ~6 : ~0);
const buttons = ['left', 'middle', 'right'];

export function createPasteControls(root) {
  const document = root.ownerDocument;
  const dialog = document.createElement('dialog');
  dialog.className = 'terminal-paste';
  dialog.setAttribute('aria-label', 'Review terminal paste');
  const preview = document.createElement('pre');
  preview.dir = 'ltr';
  const cancel = document.createElement('button');
  cancel.type = 'button';
  cancel.textContent = 'Cancel';
  cancel.autofocus = true;
  const confirm = document.createElement('button');
  confirm.type = 'button';
  confirm.textContent = 'Send to terminal';
  dialog.append(preview, cancel, confirm);
  root.append(dialog);
  return { dialog, preview, cancel, confirm };
}

// The caller owns encoding, input authority, UUIDs, and delivery receipts.
export function bindInput({ input, terminal, send, signal, canWrite, pasteControls = {}, limits = {},
  captureScroll = true, escapeFocus = false, preserveBrowserShortcuts = true, hasSelection = () => false,
  cellAt = () => null, bracketedPaste = () => terminal.dataset.bracketedPaste === 'true' }) {
  const controller = new AbortController();
  const document = input.ownerDocument;
  const dialog = pasteControls.dialog ?? document.getElementById('paste');
  const preview = pasteControls.preview ?? document.getElementById('pasteText');
  const confirm = pasteControls.confirm ?? document.getElementById('confirmPaste');
  const cancel = pasteControls.cancel ?? document.getElementById('cancelPaste');
  const maxInputBytes = limits.maxInputBytes ?? DEFAULT_INPUT_BYTES;
  if (!Number.isSafeInteger(maxInputBytes) || maxInputBytes < 1 || maxInputBytes > 1024 * 1024) {
    throw new Error('Invalid input byte limit');
  }
  const encoder = new TextEncoder();
  const note = document.createElement('p');
  preview.before(note);
  const pressed = new Map();
  const pointers = new Map();
  let composing = false;
  let committedComposition = null;
  let paste = null;
  let wheelX = 0;
  let wheelY = 0;
  let disposed = false;
  const listen = (target, name, handler, options = {}) => target.addEventListener(name, handler, { ...options, signal: controller.signal });
  const writable = () => !disposed && !signal.aborted && canWrite() && !dialog.open;
  const selected = () => Boolean(document.getSelection?.()?.toString())
    || input.selectionStart !== input.selectionEnd;
  const fits = (value, overhead = 0) => value.length <= maxInputBytes
    && encoder.encode(value).byteLength + overhead <= maxInputBytes;
  const emit = payload => {
    if (writable() && fits(payload.text || '', payload.kind === 'paste' && payload.reviewed_bracketed ? 12 : 0)) {
      send({ type: 'input', ...payload });
    }
  };
  const clearInput = () => { input.value = ''; };
  const text = value => {
    if (value && !/[\x00-\x1f\x7f]/.test(value)) emit({ kind: 'text', text: value });
  };
  const tracking = () => terminal.dataset.mouseTracking || 'none';
  const reportsMouse = () => !['none', 'false', '0', ''].includes(tracking());
  const scroll = lines => {
    if (!disposed && !signal.aborted && lines) send({ type: 'scroll', lines });
  };
  const rows = () => Math.max(1, Number(terminal.dataset.rows) || 24);

  function scrollKey(event) {
    if (!event.shiftKey || event.ctrlKey || event.altKey || event.metaKey) return false;
    const lines = { PageUp: rows() - 1 || 1, PageDown: -(rows() - 1 || 1),
      Home: 10000, End: -10000 }[event.key];
    if (lines === undefined) return false;
    if (!captureScroll) return true;
    event.preventDefault();
    scroll(lines);
    return true;
  }

  listen(input, 'keydown', event => {
    if (scrollKey(event)) return;
    if (!writable()) return;
    if (escapeFocus && event.key === 'Tab' && event.shiftKey && !event.ctrlKey && !event.altKey && !event.metaKey) return;
    if (event.isComposing || composing || event.keyCode === 229 || ['Dead', 'Process', 'Unidentified'].includes(event.key)) return;
    committedComposition = null;
    // Keep clipboard shortcuts and assistive navigation in the browser.
    if (event.metaKey || (event.ctrlKey && !event.altKey &&
      (event.key.toLowerCase() === 'v' || event.key === 'Insert'
        || (event.key.toLowerCase() === 'c' && (event.shiftKey || selected() || hasSelection()))
        || (preserveBrowserShortcuts && ['f', 'l', 'n', 'r', 't', 'w'].includes(event.key.toLowerCase()))))) return;
    if (event.shiftKey && ['Insert', 'Delete'].includes(event.key)) return;
    if (['Alt', 'AltGraph', 'Control', 'Meta', 'Shift', 'CapsLock', 'NumLock', 'ScrollLock'].includes(event.key)) return;
    const printable = Array.from(event.key).length === 1 && !/[\x00-\x1f\x7f]/.test(event.key);
    const payload = { kind: 'key', code: event.code || '', key: event.key,
      action: event.repeat ? 'repeat' : 'press', modifiers: keyModifiers(event, printable),
      consumed_modifiers: printable && event.shiftKey ? 1 : 0,
      text: printable ? event.key : '' };
    event.preventDefault();
    emit(payload);
    pressed.set(event.code || event.key, payload);
    clearInput();
  });
  listen(input, 'keyup', event => {
    const identity = event.code || event.key;
    const previous = pressed.get(identity);
    pressed.delete(identity);
    if (!previous) return;
    event.preventDefault();
    emit({ ...previous, action: 'release', modifiers: keyModifiers(event, previous.text), text: '', consumed_modifiers: 0 });
  });
  listen(input, 'compositionstart', () => { composing = true; committedComposition = null; });
  listen(input, 'compositionend', event => {
    composing = false;
    committedComposition = event.data || null;
    text(event.data);
    clearInput();
  });
  listen(input, 'beforeinput', event => {
    if (event.isComposing || composing) return;
    if (event.inputType === 'insertFromPaste' || event.inputType === 'insertFromDrop') {
      event.preventDefault();
      return;
    }
    if (committedComposition !== null && event.data === committedComposition) {
      event.preventDefault();
      if (event.cancelable) committedComposition = null;
      clearInput();
      return;
    }
    if (!writable()) event.preventDefault();
  });
  listen(input, 'input', event => {
    if (event.isComposing || composing) return;
    const value = event.data ?? input.value;
    if (event.inputType === 'insertFromPaste' || event.inputType === 'insertFromDrop') {
      clearInput();
      return;
    }
    if (committedComposition !== null && value === committedComposition) committedComposition = null;
    else { committedComposition = null; text(value); }
    clearInput();
  });
  listen(input, 'blur', () => {
    for (const previous of pressed.values()) emit({ ...previous, action: 'release', text: '', consumed_modifiers: 0 });
    pressed.clear();
    composing = false;
    committedComposition = null;
    clearInput();
  });
  listen(terminal, 'keydown', scrollKey);

  function closePaste() {
    paste = null;
    preview.textContent = '';
    note.textContent = '';
    if (dialog.open) dialog.close();
  }
  function reviewPaste(event) {
    event.preventDefault();
    if (!writable()) return;
    // Each CRLF, CR or LF is one line break. Normalize before the review, so that the user approves the text that is sent.
    const value = event.clipboardData?.getData('text/plain').replace(/\r\n?/g, '\n');
    if (!value) return;
    const bracketed = bracketedPaste();
    const oversized = !fits(value, bracketed ? 12 : 0);
    paste = oversized ? null : { text: value, reviewed_bracketed: bracketed };
    preview.textContent = value.length > maxInputBytes ? value.slice(0, maxInputBytes) : value;
    note.textContent = oversized ? `Paste exceeds the ${maxInputBytes}-byte input budget. Cancel and copy less text.`
      : bracketed ? 'Review this text. The application has bracketed paste enabled.'
        : 'Review this text. Bracketed paste is off; newlines can run commands.';
    confirm.disabled = oversized;
    dialog.showModal();
  }
  listen(input, 'paste', reviewPaste);
  listen(terminal, 'paste', reviewPaste);
  listen(confirm, 'click', event => {
    event.preventDefault();
    const approved = paste;
    const oversized = confirm.disabled;
    closePaste();
    if (!approved || oversized || !writable()) return;
    emit({ kind: 'paste', ...approved });
    input.focus({ preventScroll: true });
  });
  listen(cancel, 'click', event => { event.preventDefault(); closePaste(); });
  listen(dialog, 'cancel', closePaste);
  listen(dialog, 'close', () => { if (!dialog.open) closePaste(); });
  // A drag must never bypass the reviewed-paste path.
  for (const target of [input, terminal]) {
    listen(target, 'dragover', event => event.preventDefault());
    listen(target, 'drop', event => event.preventDefault());
  }

  function position(event) {
    // A canvas can extend past its last whole cell, so its owner maps pointers.
    const cell = cellAt(event.clientX, event.clientY);
    if (cell) return { column: cell.column, row: cell.row, column_fraction: 0, row_fraction: 0 };
    const grid = terminal.querySelector('[data-terminal-grid]');
    if (!grid) return null;
    const rect = grid.getBoundingClientRect();
    const columns = Number(terminal.dataset.columns);
    const count = Number(terminal.dataset.rows);
    if (!(rect.width > 0 && rect.height > 0 && columns > 0 && count > 0)) return null;
    const x = Math.min(columns - 0.000001, Math.max(0, (event.clientX - rect.left) * columns / rect.width));
    const y = Math.min(count - 0.000001, Math.max(0, (event.clientY - rect.top) * count / rect.height));
    return { column: Math.floor(x), row: Math.floor(y), column_fraction: x % 1, row_fraction: y % 1 };
  }
  function mouse(event, action, button) {
    const point = position(event);
    if (!point || !writable()) return false;
    emit({ kind: 'mouse', action, button, ...point, modifiers: modifierBits(event) });
    return true;
  }
  listen(terminal, 'pointerdown', event => {
    if (event.pointerType !== 'mouse' || event.shiftKey || !reportsMouse() || !buttons[event.button]) return;
    if (mouse(event, 'press', buttons[event.button])) {
      event.preventDefault();
      pointers.set(event.pointerId, buttons[event.button]);
      terminal.setPointerCapture(event.pointerId);
    }
  });
  listen(terminal, 'pointermove', event => {
    const button = pointers.get(event.pointerId);
    if (event.shiftKey || !reportsMouse() || (!button && tracking() !== 'any')) return;
    if (mouse(event, 'move', button || 'none')) event.preventDefault();
  });
  function release(event) {
    const button = pointers.get(event.pointerId);
    if (!button) return;
    pointers.delete(event.pointerId);
    mouse(event, 'release', button);
    if (terminal.hasPointerCapture(event.pointerId)) terminal.releasePointerCapture(event.pointerId);
  }
  listen(terminal, 'pointerup', release);
  listen(terminal, 'pointercancel', release);
  listen(terminal, 'lostpointercapture', release);
  listen(terminal, 'contextmenu', event => {
    if (writable() && reportsMouse() && !event.shiftKey) event.preventDefault();
  });
  listen(terminal, 'click', event => {
    if (event.button === 0 && writable() && !selected()) input.focus({ preventScroll: true });
  });
  if (captureScroll) listen(terminal, 'wheel', event => {
    if (event.ctrlKey || event.metaKey || dialog.open) return;
    const grid = terminal.querySelector('[data-terminal-grid]');
    const lineHeight = (grid?.getBoundingClientRect().height || rows() * 20) / rows();
    const scale = event.deltaMode === 2 ? rows() : event.deltaMode === 1 ? 1 : 1 / lineHeight;
    wheelY += event.deltaY * scale;
    wheelX += event.deltaX * scale;
    const vertical = Math.max(-24, Math.min(24, Math.trunc(wheelY)));
    const horizontal = Math.max(-24, Math.min(24, Math.trunc(wheelX)));
    // Carry sub-line motion only. Excess whole lines must not delay a reversal.
    wheelY %= 1;
    wheelX %= 1;
    event.preventDefault();
    if (reportsMouse() && !event.shiftKey) {
      if (!writable()) return;
      for (let i = 0; i < Math.abs(vertical); i++) mouse(event, 'press', vertical < 0 ? 'wheel_up' : 'wheel_down');
      for (let i = 0; i < Math.abs(horizontal); i++) mouse(event, 'press', horizontal < 0 ? 'wheel_left' : 'wheel_right');
    } else scroll(-(vertical || horizontal));
  }, { passive: false });

  function dispose() {
    if (disposed) return;
    disposed = true;
    controller.abort();
    signal.removeEventListener('abort', dispose);
    pressed.clear();
    for (const pointer of pointers.keys()) {
      if (terminal.hasPointerCapture(pointer)) terminal.releasePointerCapture(pointer);
    }
    pointers.clear();
    composing = false;
    committedComposition = null;
    clearInput();
    closePaste();
    note.remove();
  }
  if (signal.aborted) dispose();
  else signal.addEventListener('abort', dispose, { once: true });
  return dispose;
}
