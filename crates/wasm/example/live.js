import { mountTerminal } from './client.js';

const get = id => document.getElementById(id);
const input = get('input');
const token = get('token');
const columns = get('columns');
const rows = get('rows');
const notice = message => { get('notice').textContent = message; };

function state(mode) {
  const idle = mode === 'disconnected';
  const writer = mode === 'writer';
  get('status').textContent = {
    disconnected: 'Disconnected', connecting: 'Connecting…', 'read-only': 'Read-only', writer: 'Writer',
  }[mode];
  get('connect').disabled = token.disabled = !idle;
  get('disconnect').disabled = idle;
  get('claim').disabled = mode !== 'read-only';
  get('resize').disabled = columns.disabled = rows.disabled = !writer;
  input.placeholder = writer ? 'Type here to send input' : 'Claim the writer to type';
  if (writer) input.focus({ preventScroll: true });
}

try {
  const session = await mountTerminal(document.querySelector('main'), {
    viewport: get('terminal'), input,
    pasteControls: {
      dialog: get('paste'), preview: get('pasteText'), confirm: get('confirmPaste'), cancel: get('cancelPaste'),
    },
    onState: state, onNotice: notice,
    onLimits(limits) {
      columns.max = limits.maxColumns;
      rows.max = limits.maxRows;
    },
    onResize(width, height) {
      columns.value = width;
      rows.value = height;
    },
    onReceipt(status, pending) {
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
  get('claim').addEventListener('click', () => session.claimWriter());
  get('disconnect').addEventListener('click', () => session.disconnect());
  get('geometry').addEventListener('submit', event => {
    event.preventDefault();
    session.resize(columns.valueAsNumber, rows.valueAsNumber);
  });
  window.addEventListener('pagehide', () => { token.value = ''; });
  state('disconnected');
} catch {
  get('status').textContent = 'Cannot load WebAssembly. Build the browser package first.';
}
