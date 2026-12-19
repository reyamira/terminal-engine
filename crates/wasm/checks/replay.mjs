// Run after build.sh: node crates/wasm/checks/replay.mjs
// The same checks can run in a browser through runChecks(Replay).
function assert(condition, message) { if (!condition) throw new Error(message); }
function rejects(action, message) {
  let rejected = false;
  try { action(); } catch { rejected = true; }
  assert(rejected, message);
}
const bytes = text => Array.from(new TextEncoder().encode(text));
const event = (ms, kind) => ({ at: { secs: Math.floor(ms / 1000), nanos: (ms % 1000) * 1_000_000 }, kind });
const size = { columns: 12, rows: 4, cell_width: 10, cell_height: 20 };
const text = frame => frame.cells.map(row => row.filter(cell => cell.width).map(cell => cell.text || ' ').join('').trimEnd()).join('\n');

export function runLiveChecks(LiveTerminal) {
  rejects(() => new LiveTerminal(65548, 4), 'wrapped dimensions accepted');
  const vt = new LiveTerminal(12, 4);
  const frame = () => JSON.parse(vt.frame());
  try {
    vt.feed(Uint8Array.of(0x1b, 0x5b, 0x33));
    vt.feed(Uint8Array.of(0x31, 0x6d, 0xe7));
    vt.feed(Uint8Array.of(0x95, 0x8c));
    assert(text(frame()).startsWith('界'), 'split Unicode lost');
    assert(frame().cells[0][0].width === 2, 'wide cell lost');
    rejects(() => vt.feed(new Uint8Array(65537)), 'oversized chunk accepted');
    rejects(() => vt.resize(513, 256), 'oversized grid accepted');
    assert(frame().columns === 12, 'failed resize changed width');
    vt.resize(18, 5);
    assert(frame().columns === 18 && text(frame()).includes('界'), 'resize lost output');
    vt.feed(new TextEncoder().encode('\r\u001b[48;2;10;20;30mA\u001b[49mB'));
    const row = frame().cells.find(row => row[0].text === 'A');
    assert(row[0].explicit_background && !row[1].explicit_background, 'default background obscures graphics');
    vt.resize(320, 120);
    assert(frame().columns === 320, 'live terminal inherited the offline replay cell budget');
  } finally {
    vt.free();
  }
  rejects(frame, 'disposed live terminal remained usable');
}

export function runChecks(Replay) {
  let assertions = 0;
  const check = (condition, message) => { assert(condition, message); assertions++; };
  const portable = {
    initial_size: size,
    initial_ansi: 'Seed\r\n',
    // Invalid native bytes must never be passed to a snapshot decoder.
    native_initial: { snapshot: [255, 0, 255], continuation: null },
    retention_stop: null,
    events: [
      event(0, { type: 'started' }),
      event(0, { type: 'output', bytes: [...bytes('\u001b[1;38;2;12;34;56mA\u001b[0m'), 0xe7] }),
      event(100, { type: 'output', bytes: [0x95, 0x8c, ...bytes('e\u0301')] }),
      event(100, { type: 'input', bytes: bytes('\u001bcHACK') }),
      event(200, { type: 'resize', size: { ...size, columns: 16, rows: 5 } }),
      event(300, { type: 'output', bytes: bytes('\u001b[?1049h\u001b[HALT') }),
      event(400, { type: 'output', bytes: bytes('\u001b[?1049l\u001b]52;c;SEFDSw==\u0007') }),
      event(450, { type: 'exited', code: 7 }),
      event(500, { type: 'stopped' }),
    ],
  };
  const player = Replay.fromPortableJson(JSON.stringify(portable));
  try {
    check(player.durationMs === 500, 'portable duration');
    const partial = JSON.parse(player.seek(0));
    check(text(partial).startsWith('Seed\nA'), 'initial ANSI plus output');
    const frame = JSON.parse(player.seek(100));
    check(text(frame).startsWith('Seed\nA界e\u0301'), 'split UTF-8, combining cluster, inert input');
    check(frame.cells[1][1].width === 2 && frame.cells[1][2].width === 0, 'wide cell and spacer');
    check(frame.cells[1][3].text === 'e\u0301', 'combining cluster stays in one cell');
    check(frame.cells[1][0].foreground.join(',') === '12,34,56' && (frame.cells[1][0].flags & 1), 'resolved RGB and bold');
    check(text(JSON.parse(player.seek(300))).startsWith('ALT'), 'alternate screen');
    const end = JSON.parse(player.seek(500));
    check(end.columns === 16 && end.rows === 5 && end.exit_code === 7, 'resize and exit');
    check(text(end).startsWith('Seed\nA界e\u0301') && !text(end).includes('HACK'), 'primary screen and inert OSC clipboard');
    const rewind = JSON.parse(player.seek(0));
    check(rewind.columns === 12 && rewind.rows === 4 && rewind.exit_code === null, 'backward seek rebuilds geometry and exit');
    rejects(() => player.seek(NaN), 'NaN seek rejected');
    rejects(() => player.seek(-1), 'negative seek rejected');
    rejects(() => player.seek(Infinity), 'infinite seek rejected');
    check(JSON.parse(player.seek(Number.MAX_VALUE)).position_ms === 500, 'finite oversized seek clamps to duration');
  } finally { player.free(); }

  const cast = [ { version: 2, width: 12, height: 4, terminal_engine: { snapshot: 'invalid' } },
    [0, 'o', 'before'], [0.1, 'i', '\u001bcHACK'], [0.2, 'r', '16x5'], [0.3, 'o', '\r\u001b[2Kafter'], [0.4, 'x', '3']
  ].map(line => JSON.stringify(line)).join('\n');
  const asciicast = Replay.fromAsciicast(cast);
  try {
    const end = JSON.parse(asciicast.seek(1000));
    check(text(end).startsWith('after') && end.exit_code === 3 && end.columns === 16, 'asciicast output, resize, input policy and native extension policy');
    check(text(JSON.parse(asciicast.seek(0))).startsWith('before'), 'asciicast backward seek');
  } finally { asciicast.free(); }
  const preciseEnd = { secs: 86_399, nanos: 1 };
  const precise = Replay.fromPortableJson(JSON.stringify({ initial_size: size, initial_ansi: '',
    events: [event(0, { type: 'started' }),
      { at: preciseEnd, kind: { type: 'output', bytes: bytes('end') } },
      { at: preciseEnd, kind: { type: 'stopped' } }] }));
  try {
    check(text(JSON.parse(precise.seek(precise.durationMs))).startsWith('end'), 'end seek preserves nanosecond timestamp');
  } finally { precise.free(); }

  const invalid = value => rejects(() => Replay.fromPortableJson(JSON.stringify(value)), 'invalid portable recording rejected');
  invalid({ ...portable, initial_size: { ...size, columns: 0 } });
  invalid({ ...portable, initial_size: { ...size, columns: 512, rows: 256 } });
  invalid({ ...portable, events: [event(1, { type: 'started' }), event(2, { type: 'stopped' })] });
  invalid({ ...portable, events: [event(0, { type: 'started' }), event(2, { type: 'output', bytes: [] }), event(1, { type: 'stopped' })] });
  invalid({ ...portable, events: [event(0, { type: 'started' }), event(86_400_001, { type: 'stopped' })] });
  invalid({ ...portable, initial_ansi: 'x'.repeat(2 * 1024 * 1024 + 1) });
  invalid({ ...portable, events: Array.from({ length: 10_001 }, () => event(0, { type: 'started' })) });
  invalid({ ...portable, events: [event(0, { type: 'started' }),
    ...Array.from({ length: 65 }, () => event(0, { type: 'resize', size: { ...size, columns: 512, rows: 64 } })),
    event(1, { type: 'stopped' })] });
  rejects(() => Replay.fromAsciicast('{"version":2,"width":12,"height":4}\n[0,"o","ok"]\n[0.1,"o",4]'), 'non-string asciicast output rejected');
  rejects(() => Replay.fromAsciicast('{"version":2,"width":12,"height":4}\n[0.2,"o","ok"]\n[0.1,"o","bad"]'), 'nonmonotonic asciicast rejected');
  rejects(() => Replay.fromAsciicast('{"version":2,"width":12,"height":4}\n[0,"r","0x4"]'), 'invalid asciicast resize rejected');
  rejects(() => Replay.fromAsciicast('{"version":2,"width":12,"height":4}\n[0,"o",' + JSON.stringify('x'.repeat(2 * 1024 * 1024 + 1)) + ']'), 'oversized asciicast output rejected');
  rejects(() => Replay.fromAsciicast('{"version":3,"width":12,"height":4}'), 'unsupported asciicast rejected');
  rejects(() => Replay.fromAsciicast(' '.repeat(8 * 1024 * 1024 + 1)), 'oversized file rejected');
  for (let index = 0; index < 20; index++) {
    const replay = Replay.fromAsciicast(cast);
    check(JSON.parse(replay.seek(400)).exit_code === 3, 'repeated create/render/dispose');
    replay.free();
  }
  return { assertions: assertions + 17, result: 'passed' };
}

if (typeof process !== 'undefined' && process.versions?.node) {
  const { readFileSync } = await import('node:fs');
  const { initSync, Replay, LiveTerminal } = await import('../example/pkg/terminal_engine_wasm.js');
  initSync({ module: readFileSync(new URL('../example/pkg/terminal_engine_wasm_bg.wasm', import.meta.url)) });
  console.log(JSON.stringify(runChecks(Replay)));
  runLiveChecks(LiveTerminal);
}
