// Called inside a private real browser by browser.mjs.
export async function checkOffline(runChecks, runLiveChecks) {
  const assert = (value, message) => { if (!value) throw new Error(message); };
  const wasm = await import('/pkg/terminal_engine_wasm.js');
  const exports = await wasm.default();
  const replay = runChecks(wasm.Replay);
  runLiveChecks(wasm.LiveTerminal);
  const calls = [];
  const original = { open: window.open, fetch: window.fetch, alert: window.alert };
  const title = document.title;
  const clipboard = navigator.clipboard;
  const writeText = clipboard?.writeText;
  try {
    window.open = () => { calls.push('open'); };
    window.fetch = () => { calls.push('fetch'); throw new Error('Unexpected network callback'); };
    window.alert = () => { calls.push('alert'); };
    if (clipboard) clipboard.writeText = async () => { calls.push('clipboard'); };
    const terminal = new wasm.LiveTerminal(80, 24);
    try {
      terminal.feed(new TextEncoder().encode('\x1b]52;c;SEFDSw==\x07\x1b]0;changed\x07\x1b]8;;https://invalid.example/\x1b\\link\x1b]8;;\x1b\\\x1b[5n\x1b[6n\x1b[c'));
      const frame = JSON.parse(terminal.frame());
      assert(frame.cells.flat().some(cell => cell.text === 'l'), 'Callback probes stopped text rendering');
    } finally { terminal.free(); }
    assert(calls.length === 0, `Offline parser invoked browser callbacks: ${calls}`);
    assert(document.title === title, 'Offline OSC changed the browser title');
  } finally {
    Object.assign(window, original);
    if (clipboard) clipboard.writeText = writeText;
  }

  // Compare equal released-owner checkpoints. Linear memory cannot shrink, but must plateau.
  const samples = [];
  for (let batch = 0; batch < 5; batch++) {
    for (let cycle = 0; cycle < 20; cycle++) {
      const terminal = new wasm.LiveTerminal(80, 24);
      try {
        terminal.feed(new TextEncoder().encode('\x1b[31m界é\x1b[0m\r\n'.repeat(30)));
        terminal.resize(100, 30);
        JSON.parse(terminal.frame());
        terminal.resize(80, 24);
      } finally { terminal.free(); }
      const player = wasm.Replay.fromAsciicast('{"version":2,"width":80,"height":24}\n[0,"o","before"]\n[0.1,"r","100x30"]\n[0.2,"o","after"]');
      try { player.seek(200); player.seek(0); player.seek(200); } finally { player.free(); }
    }
    samples.push(exports.memory.buffer.byteLength);
  }
  assert(Math.max(...samples.slice(1)) - Math.min(...samples.slice(1)) <= 2 * 1024 * 1024,
    `Released WASM memory did not plateau: ${samples}`);
  return { replay, live: 'passed', callbackProbes: calls.length, releasedWasmBytes: samples,
    memoryScope: 'WASM linear memory at equal released-owner checkpoints; not total browser RSS',
    browser: navigator.userAgent };
}
