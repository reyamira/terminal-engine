import { bindInput, createPasteControls } from './input.js';
import { bindScreen } from './screen.js';

const chunkBytes = 64 * 1024;
const cursorKeys = { ArrowUp: 'A', ArrowDown: 'B', ArrowRight: 'C', ArrowLeft: 'D', Home: 'H', End: 'F' };
const functionKeys = { F1: 'P', F2: 'Q', F3: 'R', F4: 'S' };
const numberedKeys = { Insert: 2, Delete: 3, PageUp: 5, PageDown: 6,
  F5: 15, F6: 17, F7: 18, F8: 19, F9: 20, F10: 21, F11: 23, F12: 24 };
const controlKeys = { ' ': 0, '2': 0, '3': 27, '4': 28, '5': 29, '6': 30, '7': 31, '8': 127, '?': 127 };

const mouseButtons = { left: 0, middle: 1, right: 2, none: 3, wheel_up: 64, wheel_down: 65, wheel_left: 66, wheel_right: 67 };

function encodeMouse(message, modes) {
  // SGR is the only encoding without coordinate limits. Older forms stay unsupported.
  if (!modes?.mouseSgr || (message.action === 'release' && modes.mouseTracking === 'x10')) return '';
  const { modifiers } = message;
  const code = mouseButtons[message.button] + (message.action === 'move' ? 32 : 0)
    + (modifiers & 1 ? 4 : 0) + (modifiers & 4 ? 8 : 0) + (modifiers & 2 ? 16 : 0);
  return `\x1b[<${code};${message.column + 1};${message.row + 1}${message.action === 'release' ? 'm' : 'M'}`;
}

function encodeInput(message, modes) {
  if (message.kind === 'mouse') return encodeMouse(message, modes);
  if (message.type !== 'input' || message.action === 'release') return '';
  if (message.kind === 'text') return message.text;
  if (message.kind === 'paste') {
    return message.reviewed_bracketed ? `\x1b[200~${message.text}\x1b[201~` : message.text;
  }
  if (message.kind !== 'key') return '';
  const modifiers = message.modifiers & ~message.consumed_modifiers;
  const shift = Boolean(modifiers & 1);
  const control = Boolean(modifiers & 2);
  const alt = Boolean(modifiers & 4);
  const parameter = 1 + (shift ? 1 : 0) + (alt ? 2 : 0) + (control ? 4 : 0);
  const cursor = cursorKeys[message.key];
  if (cursor && modes?.applicationCursor && parameter === 1) return `\x1bO${cursor}`;
  if (cursor) return `\x1b[${parameter === 1 ? '' : `1;${parameter}`}${cursor}`;
  const functionKey = functionKeys[message.key];
  if (functionKey) return parameter === 1 ? `\x1bO${functionKey}` : `\x1b[1;${parameter}${functionKey}`;
  const number = numberedKeys[message.key];
  if (number) return `\x1b[${number}${parameter === 1 ? '' : `;${parameter}`}~`;
  let value;
  switch (message.key) {
    case 'Enter': value = '\r'; break;
    case 'Backspace': value = control ? '\x08' : '\x7f'; break;
    case 'Tab': value = '\t'; break;
    case 'Escape': value = '\x1b'; break;
    default: {
      value = message.text;
      if (!value) return '';
      if (control) {
        const code = message.key.toUpperCase().charCodeAt(0);
        const controlCode = controlKeys[message.key] ?? (code >= 64 && code <= 95 ? code - 64 : undefined);
        if (controlCode === undefined) return '';
        value = String.fromCharCode(controlCode);
      }
    }
  }
  return value ? (alt ? `\x1b${value}` : value) : '';
}

function createControls(root) {
  const document = root.ownerDocument;
  const input = document.createElement('textarea');
  input.className = 'terminal-local-input';
  input.rows = 1;
  input.autocomplete = 'off';
  input.autocapitalize = 'off';
  input.spellcheck = false;
  input.setAttribute('aria-label', 'Terminal input. Press Shift+Tab to leave the terminal.');
  Object.assign(input.style, { position: 'absolute', width: '1px', height: '1px', padding: '0',
    margin: '-1px', border: '0', overflow: 'hidden', clipPath: 'inset(50%)' });
  root.append(input);
  const pasteControls = createPasteControls(root);
  pasteControls.dialog.className += ' terminal-local-paste';
  Object.assign(pasteControls.preview.style, { whiteSpace: 'pre-wrap', overflowWrap: 'anywhere',
    maxHeight: '50vh', overflow: 'auto' });
  return { input, pasteControls };
}

/**
 * Bind an initialized, caller-owned VT to a local backend and a separate output viewport.
 * With a `surface`, the mount also draws, resizes, scrolls, selects and copies.
 */
export function mountLocalTerminal(root, { viewport, terminal, backend, surface, onFrame, onExit, onError,
  captureScroll = Boolean(surface) }) {
  if (viewport === root || !root.contains(viewport)) {
    throw new Error('The local terminal viewport must be a separate element inside root');
  }
  const window = root.ownerDocument.defaultView;
  const { input, pasteControls } = createControls(root);
  const controller = new AbortController();
  let disposed = false;
  let exited = false;
  let pendingFrame = null;
  let screen = null;
  const writable = () => !disposed && !exited;

  function scheduleFrame() {
    if (disposed || pendingFrame !== null) return;
    pendingFrame = window.requestAnimationFrame(() => {
      pendingFrame = null;
      if (disposed) return;
      screen?.paint();
      onFrame?.(terminal.frame());
    });
  }

  function resize(columns, rows) {
    if (!writable()) return;
    terminal.resize(columns, rows);
    scheduleFrame();
    backend.resize(columns, rows);
  }

  // The screen outlives input: output stays readable and selectable after exit.
  const screenController = new AbortController();
  if (surface) screen = bindScreen({ root, viewport, input, terminal, surface, canWrite: writable,
    signal: screenController.signal, resize, schedule: scheduleFrame });

  bindInput({ input, terminal: viewport, signal: controller.signal, canWrite: writable,
    pasteControls, captureScroll, escapeFocus: true, preserveBrowserShortcuts: false,
    hasSelection: () => screen?.hasSelection() ?? false,
    cellAt: (x, y) => surface?.cellAt(x, y) ?? null,
    send(message) {
      if (message.type === 'scroll') {
        const keys = screen?.scroll(message.lines);
        if (keys && writable()) backend.send(keys);
        return;
      }
      if (message.kind === 'paste') {
        if (message.reviewed_bracketed !== (viewport.dataset.bracketedPaste === 'true')) {
          onError?.('Paste mode changed. Review and approve the paste again.');
          return;
        }
        if (/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]/.test(message.text)) {
          onError?.('Paste rejected. Remove terminal control characters and try again.');
          return;
        }
      }
      const data = encodeInput(message, screen?.state?.modes);
      if (!data || !writable()) return;
      if (screen && message.kind !== 'mouse') {
        screen.clearSelection();
        terminal.scrollToBottom();
        scheduleFrame();
      }
      backend.send(data);
    },
  });

  function dispose() {
    if (disposed) return;
    disposed = true;
    controller.abort();
    screenController.abort();
    screen?.dispose();
    if (pendingFrame !== null) window.cancelAnimationFrame(pendingFrame);
    pendingFrame = null;
    input.remove();
    pasteControls.dialog.remove();
    backend.dispose();
  }

  try {
    backend.start({
      write(data) {
        if (!writable() || !data.byteLength) return;
        if (data.byteLength <= chunkBytes) terminal.feed(data);
        else {
          for (let offset = 0; offset < data.byteLength; offset += chunkBytes) {
            terminal.feed(data.subarray(offset, offset + chunkBytes));
          }
        }
        scheduleFrame();
      },
      exit(code) {
        if (!writable()) return;
        exited = true;
        input.disabled = true;
        controller.abort();
        onExit?.(code);
      },
      error(message) {
        if (writable()) onError?.(message);
      },
    });
    scheduleFrame();
  } catch (error) {
    try { dispose(); }
    catch (disposeError) { throw new AggregateError([error, disposeError], 'Local terminal startup and cleanup failed'); }
    throw error;
  }

  return {
    focus() { if (writable()) input.focus({ preventScroll: true }); },
    resize,
    dispose,
  };
}
