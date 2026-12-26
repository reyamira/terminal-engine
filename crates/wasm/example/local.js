import { bindInput, createPasteControls } from './input.js';
import { bindScreen } from './screen.js';

const chunkBytes = 64 * 1024;

/** The terminal encodes input, because only it knows the modes that the program selected. */
function encodeInput(terminal, message) {
  switch (message.kind) {
    case 'text': return terminal.encodeKey('', '', 'press', 0, 0, message.text);
    case 'key': return terminal.encodeKey(message.code, message.key, message.action,
      message.modifiers, message.consumed_modifiers, message.text);
    case 'mouse': return terminal.encodeMouse(message.action, message.button, message.column, message.row,
      message.column_fraction, message.row_fraction, message.modifiers);
    case 'paste': return terminal.encodePaste(message.text, message.reviewed_bracketed);
    default: throw new Error(`Unknown terminal input: ${message.kind}`);
  }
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
    if (disposed || pendingFrame !== null || (surface?.suspended && !onFrame)) return;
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
    bracketedPaste: () => terminal.bracketedPaste,
    send(message) {
      if (message.type === 'scroll') {
        const keys = screen?.scroll(message.lines);
        if (keys && writable()) backend.send(keys);
        return;
      }
      if (!writable()) return;
      if (message.kind === 'paste') {
        if (message.reviewed_bracketed !== terminal.bracketedPaste) {
          onError?.('Paste mode changed. Review and approve the paste again.');
          return;
        }
        // Native encoding would replace these with spaces, which is not the text that the user approved.
        if (/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]/.test(message.text)) {
          onError?.('Paste rejected. Remove terminal control characters and try again.');
          return;
        }
      }
      const data = encodeInput(terminal, message);
      if (!data) return;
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
