// Run: node crates/wasm/checks/delta.mjs
import assert from 'node:assert/strict';
import { FrameDecoder } from '../example/delta.js';

const image = {
  x: 0, y: 0, width: 128, height: 128,
  sourceX: 0, sourceY: 0, sourceWidth: 128, sourceHeight: 128,
  imageWidth: 128, imageHeight: 128,
  rgba: Buffer.alloc(128 * 128 * 4, 255).toString('base64'), layer: 'aboveText', z: 0,
};
const viewport = ['\x1b[H\x1b[2J', ...Array.from({ length: 24 }, (_, row) =>
  `\x1b[${row + 1};1H${'unchanged'.padEnd(80)}`), '\x1b[24;1H\x1b[?25h'];
const full = (frameId = 1, overrides = {}) => ({
  type: 'frame', frameId, baseFrame: null, columns: 80, rows: 24,
  mouseTracking: 'none', mouseSgr: false, bracketedPaste: false,
  scrollbackAllowed: true, viewport, images: [image], ...overrides,
});
const delta = (frameId = 2, overrides = {}) => ({
  type: 'frame', frameId, baseFrame: frameId - 1, columns: 80, rows: 24,
  mouseTracking: 'none', mouseSgr: false, bracketedPaste: false,
  scrollbackAllowed: true, viewportDelta: [], images: [0], ...overrides,
});
const setup = () => {
  const decoder = new FrameDecoder();
  decoder.decode(full());
  assert(decoder.ack(1));
  return decoder;
};

{
  const decoder = new FrameDecoder();
  const initial = decoder.decode(full());
  assert.equal(initial.ansi, viewport.join(''));
  assert.deepEqual(initial.images, [image]);
  assert(!decoder.ack(undefined));
  assert(!decoder.ack(999));
  assert.throws(() => decoder.decode(delta()), /baseline/, 'unacknowledged frames cannot become baselines');
  assert(decoder.ack(1));
  assert(!decoder.ack(1));
  const replacement = '\x1b[11;1Hunicode 界 🦀'.padEnd(80);
  const moved = { ...image, x: 8, rgba: 0 };
  const wire = delta(2, { viewportDelta: [[11, replacement]], images: [moved], bracketedPaste: true });
  const updated = decoder.decode(wire);
  const expectedParts = viewport.slice();
  expectedParts[11] = replacement;
  assert.equal(updated.ansi, expectedParts.join(''));
  assert.deepEqual(updated.images, [{ ...image, x: 8 }]);
  assert.equal(updated.bracketedPaste, true);
  assert(decoder.ack(2));
  const unchanged = decoder.decode(delta(3));
  assert.equal(unchanged.ansi, updated.ansi);
  assert.deepEqual(unchanged.images, updated.images);
  assert(decoder.ack(3));
  const removed = decoder.decode(delta(4, { images: [] }));
  assert.deepEqual(removed.images, [], 'empty placement list removes graphics');

  const fullBytes = Buffer.byteLength(JSON.stringify(full(2, {
    viewport: expectedParts, images: [{ ...image, x: 8 }], bracketedPaste: true,
  })));
  const deltaBytes = Buffer.byteLength(JSON.stringify(wire));
  assert(deltaBytes * 10 < fullBytes);
  console.log(`Reconstructed wire bytes: full=${fullBytes}, delta=${deltaBytes}, saved=${fullBytes - deltaBytes} (${(100 * (fullBytes - deltaBytes) / fullBytes).toFixed(2)}%)`);
}

{
  const decoder = setup();
  const resized = decoder.decode(full(2, { columns: 81, viewport: ['header', 'tail'], images: [] }));
  assert.equal(resized.ansi, 'headertail');
  assert(decoder.ack(2));
  assert.throws(() => decoder.decode(delta(3)), /baseline/, 'dimensions cannot change through deltas');
  decoder.reset();
  assert.throws(() => decoder.decode(delta()), /baseline/, 'reconnect cannot reuse an old baseline');
  assert.equal(decoder.decode(full()).ansi, viewport.join(''));
}

{
  const decoder = setup();
  const second = { ...image, rgba: Buffer.alloc(128 * 128 * 4).toString('base64'), z: 1 };
  decoder.decode(delta(2, { images: [0, second] }));
  assert(decoder.ack(2));
  assert.deepEqual(decoder.decode(delta(3, { images: [1, 0] })).images, [second, image]);
}

for (const overrides of [
  { baseFrame: 0 }, { baseFrame: 2 }, { frameId: 1 }, { frameId: Number.MAX_SAFE_INTEGER + 1 },
  { viewport: [] }, { viewportDelta: [[-1, 'bad']] }, { viewportDelta: [[26, 'bad']] },
  { viewportDelta: [[1, 1]] }, { viewportDelta: [[1, 'a'], [1, 'b']] },
  { viewportDelta: [[1, 'x'.repeat(2 * 1024 * 1024 + 1)]] },
  { images: [-1] }, { images: [1] }, { images: [{ ...image, rgba: 1 }] },
  { images: [{ ...image, rgba: 0, imageWidth: 127 }] }, { images: [{ ...image, rgba: 'bad' }] },
  { images: Array.from({ length: 1025 }, () => 0) },
  { columns: 0 }, { rows: 501 },
]) {
  assert.throws(() => setup().decode(delta(2, overrides)), /baseline/);
}
for (const overrides of [
  { viewport: [] }, { viewport: ['only one'] }, { viewport: ['header', 1] },
  { viewportDelta: [] }, { images: [0] }, { images: [{ ...image, rgba: 0 }] },
]) {
  assert.throws(() => new FrameDecoder().decode(full(1, overrides)), /baseline/);
}

{
  const decoder = new FrameDecoder();
  const legacy = { type: 'frame', columns: 80, rows: 24, ansi: 'legacy snapshot', images: [image] };
  assert.equal(decoder.decode(legacy), legacy);
  assert(decoder.ack(undefined));
  assert.throws(() => decoder.decode(delta()), /baseline/);
}
console.log('Browser delta reconstruction checks passed');
