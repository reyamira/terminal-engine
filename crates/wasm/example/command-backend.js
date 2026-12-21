// Example only: a small line editor that turns "run this line" into a LocalBackend.
// A shell compiled to WASM, a worker or an interpreter can supply `execute`.
const encoder = new TextEncoder();
const newlines = text => text.replace(/\r?\n/g, '\r\n');

/**
 * `execute(line, { write, columns, rows, signal, readKey })` returns or resolves to
 * `{ stdout, stderr }`, or streams through `write`. `readKey` supports full-screen programs.
 */
export function createCommandBackend({ execute, prompt = '$ ', greeting = '' }) {
  let events;
  let line = '';
  let running = null;
  let waiting = null;
  const size = {};
  const write = text => events.write(encoder.encode(text));

  async function run(command) {
    const controller = running = new AbortController();
    const { signal } = controller;
    try {
      const result = await execute(command, { signal, ...size,
        write: text => { if (!signal.aborted) write(text); },
        readKey: () => new Promise((resolve, reject) => {
          waiting = resolve;
          signal.addEventListener('abort', () => reject(signal.reason), { once: true });
        }) });
      if (!signal.aborted) write(newlines((result?.stdout ?? '') + (result?.stderr ?? '')));
    } catch (error) {
      if (!signal.aborted) write(`${newlines(String(error?.message ?? error))}\r\n`);
    }
    if (running !== controller) return;
    running = waiting = null;
    write(prompt);
  }

  function interrupt() {
    running?.abort();
    running = waiting = null;
    line = '';
    write(`^C\r\n${prompt}`);
  }

  return {
    start(target) { events = target; write(newlines(greeting) + prompt); },
    send(data) {
      if (data === '\x03') return interrupt();
      if (waiting) { const resolve = waiting; waiting = null; return resolve(data); }
      if (running) return;
      // Editing keys and other escape sequences are left to a real shell.
      if (data.startsWith('\x1b') && !data.startsWith('\x1b[200~')) return;
      for (const character of data.replace(/\x1b\[20[01]~/g, '')) {
        if (character === '\r' || character === '\n') {
          const command = line;
          line = '';
          write('\r\n');
          if (command.trim()) { run(command); return; }
          write(prompt);
        } else if (character === '\x7f') {
          const removed = Array.from(line).pop();
          if (!removed) continue;
          line = line.slice(0, -removed.length);
          // Redraw instead of guessing the width of the removed text.
          write(`\r\x1b[K${prompt}${line}`);
        } else if (character >= ' ') { line += character; write(character); }
      }
    },
    resize(columns, rows) { Object.assign(size, { columns, rows }); },
    dispose() { running?.abort(); running = waiting = null; },
  };
}
