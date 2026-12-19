import init from './pkg/terminal_engine_wasm.js';
import { BrowserSession } from './connection.js';
import { bindInput } from './input.js';
import { createView } from './view.js';

let ready;
function initialize() {
  // Concurrent mounts must share a single wasm-bindgen instance and memory.
  return ready ??= init().catch(error => { ready = undefined; throw error; });
}

function createPasteControls(root) {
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

/** Mount without connecting. The embedder owns access prompts and writer consent. */
export async function mountTerminal(root, {
  viewport, input, pasteControls, onState, onNotice, onReceipt, onResize, onLimits,
} = {}) {
  await initialize();
  const terminal = viewport ?? root.ownerDocument.createElement('div');
  if (!viewport) {
    terminal.className = 'terminal-viewport';
    terminal.tabIndex = 0;
    terminal.setAttribute('aria-label', 'Terminal output');
    root.append(terminal);
  }
  const ownInput = !input;
  if (ownInput) {
    input = root.ownerDocument.createElement('textarea');
    input.rows = 1;
    input.autocomplete = 'off';
    input.autocapitalize = 'off';
    input.spellcheck = false;
    input.setAttribute('aria-label', 'Terminal input');
    root.append(input);
  }
  const ownDialog = !pasteControls;
  pasteControls ??= createPasteControls(root);
  const initialDisabled = input.disabled;
  input.disabled = true;
  let view;
  let geometry;
  const send = message => session.send(message);
  const session = new BrowserSession({
    state(mode, signal) {
      input.disabled = mode !== 'writer';
      if (mode === 'disconnected') {
        // The connection abort signal owns view and input cleanup.
        view = geometry = undefined;
        input.value = '';
      } else if (signal && !view) {
        const limits = session.limits;
        view = createView({ terminal, signal, limits });
        bindInput({ terminal, input, pasteControls, send, signal, limits, canWrite: () => session.canWrite });
        onLimits?.(limits);
      }
      onState?.(mode);
    },
    render(frame) {
      view.render(frame);
      if (geometry?.columns !== frame.columns || geometry.rows !== frame.rows) {
        geometry = { columns: frame.columns, rows: frame.rows };
        onResize?.(frame.columns, frame.rows);
      }
    },
    notice(message) { onNotice?.(message); },
    receipt(status, pending, id) { onReceipt?.(status, pending, id); },
  });
  const events = new AbortController();
  function dispose() {
    if (events.signal.aborted) return;
    events.abort();
    session.dispose();
    if (!viewport) terminal.remove();
    if (ownDialog) pasteControls.dialog.remove();
    if (ownInput) input.remove();
    else input.disabled = initialDisabled;
  }
  root.ownerDocument.defaultView.addEventListener('pagehide', event => {
    if (event.persisted) session.disconnect();
    else dispose();
  }, { signal: events.signal });
  return {
    connect: token => session.connect(token),
    disconnect: () => session.disconnect(),
    claimWriter: () => send({ type: 'claim' }),
    focus: () => input.focus({ preventScroll: true }),
    resize(columns, rows) {
      if (!session.canWrite) return false;
      const { maxColumns, maxRows } = session.limits;
      if (!Number.isInteger(columns) || !Number.isInteger(rows) || columns < 1 || rows < 1 ||
          columns > maxColumns || rows > maxRows) {
        throw new RangeError('Invalid terminal dimensions');
      }
      return send({ type: 'resize', columns, rows });
    },
    get canWrite() { return session.canWrite; },
    get limits() { return session.limits; },
    dispose,
  };
}
