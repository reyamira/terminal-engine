// Run after build.sh: node crates/wasm/checks/packed.mjs
// Patches a grid from incremental frames and compares it with independent JSON frames.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { deflateSync } from 'node:zlib';
import * as base from '../example/pkg/terminal_engine_wasm.js';
import * as webgpu from '../example/pkg-webgpu/terminal_engine_webgpu.js';
import * as packed from '../example/packed.js';

const load = async (module, file) => module.default({ module_or_path: await readFile(new URL(`../example/${file}`, import.meta.url)) });
const modules = { base: [base.LiveTerminal, await load(base, 'pkg/terminal_engine_wasm_bg.wasm')],
  webgpu: [webgpu.LiveTerminal, await load(webgpu, 'pkg-webgpu/terminal_engine_webgpu_bg.wasm')] };
const encoder = new TextEncoder();
const feed = (terminal, text) => {
  const bytes = encoder.encode(text);
  for (let at = 0; at < bytes.length; at += 65536) terminal.feed(bytes.subarray(at, at + 65536));
};
const rgb = value => [value >> 16 & 255, value >> 8 & 255, value & 255];

class Mirror {
  constructor(terminal) { this.terminal = terminal; this.reader = new packed.FrameReader(terminal); this.grid = []; }
  update() {
    this.last = null;
    return this.reader.read(frame => {
      if (frame.change === 'full') {
        assert.equal(frame.changedRows.length, frame.rows);
        this.grid = [];
      }
      frame.changedRows.forEach((row, index) => {
        this.grid[row] = Array.from({ length: frame.columns }, (_, column) => {
          const at = (index * frame.columns + column) * packed.CELL_WORDS;
          const cell = { text: packed.cellText(frame, at), foreground: rgb(packed.cellForeground(frame.cells, at)),
            background: rgb(packed.cellBackground(frame.cells, at)), width: packed.cellWidth(frame.cells, at),
            flags: packed.cellFlags(frame.cells, at) | packed.cellUnderline(frame.cells, at) << 8 };
          if (packed.cellHasBackground(frame.cells, at)) cell.explicit_background = true;
          return cell;
        });
      });
      if (frame.placements) this.placements = frame.placements;
      this.state = { cursor: frame.cursor, scroll: frame.scroll, modes: frame.modes, background: frame.background };
      this.last = { change: frame.change, rows: [...frame.changedRows], placements: frame.placements };
    });
  }
  check(label) {
    const expected = JSON.parse(this.terminal.frame());
    const { cursor } = this.state;
    assert.deepEqual(cursor.visible ? [cursor.column, cursor.row] : null, expected.cursor, label);
    assert.deepEqual(rgb(this.state.background), expected.default_background, label);
    for (const row of expected.cells) for (const cell of row) cell.width ??= 1;
    assert.deepEqual(this.grid, expected.cells, label);
  }
}

function png(width, height, pixel) {
  const crcTable = Uint32Array.from({ length: 256 }, (_, n) => { for (let k = 0; k < 8; k++) n = n & 1 ? 0xedb88320 ^ n >>> 1 : n >>> 1; return n; });
  const chunk = (type, data) => {
    const body = Buffer.concat([Buffer.from(type), data]);
    let crc = 0xffffffff;
    for (const byte of body) crc = crcTable[(crc ^ byte) & 255] ^ crc >>> 8;
    const out = Buffer.alloc(body.length + 8);
    out.writeUInt32BE(data.length, 0); body.copy(out, 4); out.writeUInt32BE((crc ^ 0xffffffff) >>> 0, body.length + 4);
    return out;
  };
  const head = Buffer.alloc(13);
  head.writeUInt32BE(width, 0); head.writeUInt32BE(height, 4); head.set([8, 6, 0, 0, 0], 8);
  const raw = Buffer.concat(Array.from({ length: height }, (_, y) => Buffer.from([0, ...Array.from({ length: width }, (_, x) => pixel(x, y)).flat()])));
  return Buffer.concat([Buffer.from('\x89PNG\r\n\x1a\n', 'latin1'), chunk('IHDR', head), chunk('IDAT', deflateSync(raw)), chunk('IEND', Buffer.alloc(0))]);
}

let seed;
const random = limit => { seed = Math.imul(seed ^ seed >>> 15, 0x2c1b3c6d) + 0x9e3779b9 | 0; return (seed >>> 1) % limit; };
const pieces = ['plain text', '日本語', 'e\u0301\u0302', '👩‍🚀', '\r\n', '\r\n\r\n', '\x1b[31;1m', '\x1b[48;2;1;2;3m', '\x1b[4:3;58;5;9m', '\x1b[7m', '\x1b[0m',
  '\x1b[2J', '\x1b[K', '\x1b[?25l', '\x1b[?25h', '\x1b[?1049h', '\x1b[?1049l', '\x1b[3 q', '\x1b[L', '\x1b[M', '\x1b]11;#102030\x07', '\x1b[?5h', '\x1b[?5l'];

function check(name, LiveTerminal, exports) {
  // Random operations, two readers at different speeds, and the JSON frame interleaved.
  {
    const terminal = LiveTerminal.withOptions(40, 12, { scrollbackLines: 200 });
    const fast = new Mirror(terminal);
    const slow = new Mirror(terminal);
    const kinds = {};
    seed = 0x2f6e2b1;
    for (let step = 0; step < 4000; step++) {
      switch (random(12)) {
        case 0: feed(terminal, `\x1b[${1 + random(12)};${1 + random(40)}H`); break;
        case 1: terminal.scroll(random(9) - 4); break;
        case 2: if (random(8) === 0) terminal.resize(20 + random(40), 4 + random(16)); break;
        case 3: terminal.scrollToBottom(); break;
        default: feed(terminal, pieces[random(pieces.length)]);
      }
      const kind = fast.update();
      kinds[kind] = (kinds[kind] ?? 0) + 1;
      fast.check(`fast reader at step ${step}`);
      if (random(7) === 0) { slow.update(); slow.check(`slow reader at step ${step}`); }
    }
    assert(['none', 'state', 'partial', 'full'].every(kind => kinds[kind] > 50), `every update kind occurs: ${JSON.stringify(kinds)}`);
    console.log(name, 'update kinds', kinds);
    terminal.free();
  }

  {
    const terminal = LiveTerminal.withOptions(80, 24, {});
    const view = new Mirror(terminal);
    assert.equal(view.update(), 'full');
    assert.equal(view.update(), 'none');
    feed(terminal, '\x1b[5;7H');
    assert.equal(view.update(), 'state', 'a cursor move carries no cells');
    assert.deepEqual([view.state.cursor.column, view.state.cursor.row], [6, 4]);
    feed(terminal, 'x');
    assert.equal(view.update(), 'partial');
    assert.deepEqual(view.last.rows, [4], 'one character sends one row');
    feed(terminal, 'y');
    assert.throws(() => view.reader.read(() => { throw new Error('draw failed'); }), /draw failed/);
    assert.equal(view.update(), 'partial', 'a failed draw is repeated');
    view.check('after retry');
    feed(terminal, '\x1b[?2004h\x1b[?1h\x1b[?1002h\x1b[?1006h');
    assert.equal(view.update(), 'state');
    assert.deepEqual(view.state.modes, { alternateScreen: false, bracketedPaste: true, applicationCursor: true,
      alternateScroll: true, mouseTracking: 'button', mouseSgr: true });
    const { revision } = view.reader;
    terminal.resize(60, 20);
    assert.equal(view.update(), 'full', 'resize resynchronizes');
    assert.equal(terminal.updateFrame(revision), 3, 'a revision from before a resize is not a baseline');
    assert.equal(terminal.updateFrame(1e9), 3, 'an unknown revision is not a baseline');
    terminal.free();
  }

  {
    const terminal = LiveTerminal.withOptions(80, 24, { scrollbackLines: 5000 });
    const view = new Mirror(terminal);
    feed(terminal, Array.from({ length: 5000 }, (_, i) => `line ${i} 履歴`).join('\r\n'));
    view.update();
    const text = row => view.grid[row].map(cell => cell.text || (cell.width ? ' ' : '')).join('').trimEnd();
    assert.equal(text(23), 'line 4999 履歴');
    terminal.scrollToRow(0);
    view.update();
    assert.equal(text(0), 'line 0 履歴', '5,000 lines are retained');
    assert.equal(view.state.scroll.offset, 0);
    assert(!view.state.cursor.visible, 'the cursor is outside a scrolled viewport');
    feed(terminal, '\r\nnew output');
    view.update();
    assert.equal(text(0), 'line 0 履歴', 'new output does not move a scrolled viewport');
    terminal.select(0, 10, 7, 12, false);
    view.update();
    terminal.scrollToBottom();
    assert.equal(terminal.selectionText(), 'line 10 履歴\nline 11 履歴\nline 12', 'selection survives scrolling');
    terminal.selectWord(0, 12);
    assert.equal(terminal.selectionText(), 'line');
    terminal.selectLine(3, 12);
    assert.equal(terminal.selectionText(), 'line 12 履歴');
    terminal.clearSelection();
    assert.equal(terminal.selectionText(), '');
    feed(terminal, '\x1b[?1049h\x1b[HMail');
    view.update();
    assert(view.state.modes.alternateScreen);
    assert.equal(view.state.scroll.total, 24, 'the alternate screen has no history');
    feed(terminal, '\x1b[?1049l');
    view.update();
    assert.equal(text(23), 'new output');
    feed(terminal, '\r\nmore'.repeat(20000));
    view.update();
    assert(view.state.scroll.total < 7000, `history is bounded: ${view.state.scroll.total}`);
    terminal.free();
    const plain = new LiveTerminal(80, 24);
    feed(plain, 'a\r\n'.repeat(5000));
    const none = new Mirror(plain);
    none.update();
    assert.equal(none.state.scroll.total, 24, 'the existing constructor keeps no history');
    feed(plain, '\x1b_Ga=T,f=32,s=1,v=1,i=7;/wAA/w==\x1b\\');
    none.update();
    assert.deepEqual(none.placements, [], 'the existing constructor stores no images');
    assert.equal(plain.imageInfo(7), undefined);
    assert.equal(plain.tickImages(0), undefined);
    plain.free();
  }


  {
    const terminal = LiveTerminal.withOptions(40, 12, { imageBytes: 1 << 20, cellWidth: 10, cellHeight: 20, scrollbackLines: 100 });
    const view = new Mirror(terminal);
    view.update();
    const image = png(64, 48, (x, y) => [x * 4, y * 5, 128, 255]).toString('base64');
    feed(terminal, `\x1b[3;5H\x1b_Ga=T,f=100,i=9,c=8,r=4,q=2;${image}\x1b\\`);
    assert.equal(view.update(), 'partial');
    const [placement] = view.placements;
    assert.deepEqual([placement.imageId, placement.column, placement.row, placement.width, placement.height,
      placement.sourceWidth, placement.sourceHeight, placement.layer], [9, 4, 2, 80, 80, 64, 48, 'aboveText']);
    const [width, height, low, high] = terminal.imageInfo(9);
    assert.deepEqual([width, height, high * 2 ** 32 + low], [64, 48, placement.generation]);
    const pixels = terminal.imagePixels(9);
    assert.equal(pixels.buffer, exports.memory.buffer, 'pixels are borrowed, not copied');
    assert.equal(pixels.length, 64 * 48 * 4);
    assert.deepEqual([...pixels.subarray((5 * 64 + 7) * 4, (5 * 64 + 7) * 4 + 4)], [28, 25, 128, 255]);
    feed(terminal, 'text');
    view.update();
    assert.equal(view.last.placements, null, 'unrelated output does not resend placements');
    feed(terminal, '\r\n'.repeat(12));
    view.update();
    assert(view.placements.length === 0 || view.placements[0].row < 0, 'images scroll with text');
    terminal.scroll(-100);
    view.update();
    assert.equal(view.placements[0].generation, placement.generation, 'scrollback keeps the image');
    feed(terminal, '\x1b_Ga=T,f=24,s=1,v=1,i=9,q=2;AQID\x1b\\');
    view.update();
    assert.notEqual(terminal.imageInfo(9)[2], low, 'replacement changes the generation');
    assert.deepEqual([...terminal.imagePixels(9)], [1, 2, 3, 255], 'RGB expands to RGBA');
    feed(terminal, '\x1b_Ga=d,d=I,i=9,q=2\x1b\\');
    view.update();
    assert.deepEqual(view.placements, []);
    assert.equal(terminal.imagePixels(9), undefined);
    for (const transfer of ['f', 't', 's']) {
      feed(terminal, `\x1b_Ga=T,f=32,s=1,v=1,i=5,t=${transfer},q=2;${Buffer.from('/etc/passwd').toString('base64')}\x1b\\`);
      assert.equal(terminal.imageInfo(5), undefined, `transfer ${transfer} cannot name host resources`);
    }
    feed(terminal, `\x1b_Ga=T,f=100,i=6,q=2;${Buffer.from('not a png').toString('base64')}\x1b\\`);
    feed(terminal, `\x1b_Ga=T,f=100,i=6,q=2;${image.slice(0, 80)}\x1b\\ok`);
    assert.equal(terminal.imageInfo(6), undefined, 'damaged PNG data is rejected');
    for (let id = 100; id < 200; id++) feed(terminal, `\x1b_Ga=t,f=100,i=${id},q=2;${image}\x1b\\`);
    const kept = Array.from({ length: 100 }, (_, i) => terminal.imageInfo(100 + i)).filter(Boolean).length;
    assert(kept * 64 * 48 * 4 <= 1 << 20, `storage stays within its limit: ${kept} images`);
    terminal.free();
  }

  for (const options of [{ scrollbackLines: -1 }, { scrollbackLines: 1.5 }, { scrollbackLines: 1e9 }, { imageBytes: '5' }, { cellWidth: 1000 }]) {
    assert.throws(() => LiveTerminal.withOptions(80, 24, options), /must be an integer/);
  }

  {
    const terminal = LiveTerminal.withOptions(200, 60, {});
    const reader = new packed.FrameReader(terminal);
    feed(terminal, Array.from({ length: 60 }, (_, i) => `\x1b[${i + 1};1H${String(i).repeat(200).slice(0, 200)}`).join(''));
    reader.read(() => {});
    const time = (count, run) => { const start = performance.now(); for (let i = 0; i < count; i++) run(i); return ((performance.now() - start) / count).toFixed(3); };
    console.log(name, 'milliseconds per 200x60 update', {
      json: time(20, i => { feed(terminal, `\x1b[9;1H${i}`); JSON.parse(terminal.frame()); }),
      packedFull: time(50, () => { reader.invalidate(); reader.read(() => {}); }),
      packedRow: time(500, i => { feed(terminal, `\x1b[9;1H${i}`); reader.read(() => {}); }),
      cursorOnly: time(500, i => { feed(terminal, `\x1b[${1 + i % 60};3H`); reader.read(() => {}); }),
    });
    terminal.free();
  }
}
for (const [name, [LiveTerminal, exports]] of Object.entries(modules)) check(name, LiveTerminal, exports);

// The same output must give the same cells, state and selection in both modules.
{
  const pair = Object.values(modules).map(([LiveTerminal]) => LiveTerminal.withOptions(40, 12, { scrollbackLines: 200, cellWidth: 8, cellHeight: 16 }));
  const views = pair.map(terminal => new Mirror(terminal));
  const each = run => pair.map(run);
  // A native frame does not distinguish a typed space from an empty cell.
  const normal = grid => grid.map(row => row.map(cell => ({ ...cell, text: cell.text === ' ' ? '' : cell.text })));
  seed = 0x51ed2701;
  for (let step = 0; step < 3000; step++) {
    const [kind, a, b, c] = [random(14), random(4096), random(4096), random(4096)];
    if (kind === 0) each(t => feed(t, `\x1b[${1 + a % 12};${1 + b % 40}H`));
    else if (kind === 1) each(t => t.scroll(a % 9 - 4));
    else if (kind === 2 && a % 8 === 0) each(t => t.resize(20 + b % 40, 4 + c % 16));
    else if (kind === 3) each(t => t.scrollToBottom());
    else each(t => feed(t, pieces[a % pieces.length]));
    views.forEach(view => view.update());
    assert.deepEqual(normal(views[1].grid), normal(views[0].grid), `cells at step ${step}`);
    assert.deepEqual(views[1].state, views[0].state, `state at step ${step}`);
    if (kind === 4) {
      const { total } = views[0].state.scroll;
      const texts = each(t => { t.select(a % 20, b % total, c % 20, (b + 2) % total, a % 2 === 0); const text = t.selectionText(); t.clearSelection(); return text; });
      assert.equal(texts[1], texts[0], `selection at step ${step}`);
    }
  }
  each(t => t.free());
}
console.log('Packed frame checks passed');
