import init from './pkg/terminal_engine_wasm.js';
import { BrowserSession } from './connection.js';
import { bindInput } from './input.js';
import { createView } from './view.js';

const get = id => document.getElementById(id);
const terminal = get('terminal');
const input = get('input');
const token = get('token');
const columns = get('columns');
const rows = get('rows');
const notice = message => { get('notice').textContent = message; };
const send = message => session.send(message);
let view;
let geometry;

function state(mode, signal) {
  const idle = mode === 'disconnected';
  const writer = mode === 'writer';
  get('status').textContent = {
    disconnected: 'Disconnected', connecting: 'Connecting…', 'read-only': 'Read-only', writer: 'Writer',
  }[mode];
  get('connect').disabled = token.disabled = !idle;
  get('disconnect').disabled = idle;
  get('claim').disabled = mode !== 'read-only';
  get('resize').disabled = columns.disabled = rows.disabled = input.disabled = !writer;
  input.placeholder = writer ? 'Type here to send input' : 'Claim the writer to type';
  if (idle) {
    view?.dispose();
    view = geometry = undefined;
    terminal.replaceChildren();
    input.value = '';
  } else if (signal && !view) {
    view = createView({ terminal, send, signal });
    bindInput({ terminal, input, send, signal, canWrite: () => session.canWrite });
  }
  if (writer) input.focus({ preventScroll: true });
}

const session = new BrowserSession({
  state, notice,
  render(frame) {
    view.render(frame);
    if (geometry?.columns !== frame.columns || geometry.rows !== frame.rows) {
      geometry = { columns: frame.columns, rows: frame.rows };
      columns.value = frame.columns;
      rows.value = frame.rows;
    }
  },
  receipt(status, pending) {
    get('receipt').textContent = `Input: ${status} · ${pending} pending`;
    if (['unknown', 'interrupted', 'rejected'].includes(status)) {
      notice(`Input ${status}. Check the terminal before typing again. No automatic retry.`);
    }
  },
});

get('attach').addEventListener('submit', event => {
  event.preventDefault();
  notice('');
  session.connect(token.value);
  token.value = '';
});
get('claim').addEventListener('click', () => send({ type: 'claim' }));
get('disconnect').addEventListener('click', () => session.disconnect());
get('geometry').addEventListener('submit', event => {
  event.preventDefault();
  send({ type: 'resize', columns: columns.valueAsNumber, rows: rows.valueAsNumber });
});
window.addEventListener('pagehide', event => {
  token.value = '';
  if (event.persisted) session.disconnect();
  else session.dispose();
});
try {
  await init();
  state('disconnected');
} catch {
  get('status').textContent = 'Cannot load WebAssembly. Build the browser package first.';
}
