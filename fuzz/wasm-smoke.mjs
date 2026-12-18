// Usage: node fuzz/wasm-smoke.mjs [path/to/terminal_engine_wasm.js] [mutations]
// Build the public WASM package with build-wasm.sh first. No PTY or network.
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { pathToFileURL } from 'node:url';
import { resolve } from 'node:path';
const moduleUrl = process.argv[2] ? pathToFileURL(resolve(process.argv[2])) : new URL('./wasm-pkg/terminal_engine_wasm.js', import.meta.url);
const count = Number(process.argv[3] ?? 32);
assert(Number.isInteger(count) && count >= 1 && count <= 4096, 'mutation count must be 1..4096');
const { initSync, Replay } = await import(moduleUrl.href);
initSync({ module: readFileSync(new URL('./terminal_engine_wasm_bg.wasm', moduleUrl)) });
let accepted = 0, rejected = 0;
function frame(player, time) {
  const value = JSON.parse(player.seek(time));
  assert(value.columns > 0 && value.rows > 0 && value.columns * value.rows <= 32768);
  assert.equal(value.cells.length, value.rows);
  for (const row of value.cells) assert.equal(row.length, value.columns);
  return value;
}
function check(player) {
  try {
    const end = frame(player, player.durationMs);
    frame(player, 0);
    assert.deepEqual(frame(player, player.durationMs), end, 'backward/forward seek must rebuild the same frame');
    assert.deepEqual(frame(player, Number.MAX_VALUE), end, 'oversized finite seek must clamp');
    for (const time of [-1, NaN, Infinity, -Infinity]) assert.throws(() => player.seek(time));
    assert.deepEqual(frame(player, player.durationMs), end, 'rejected seek must not change state');
    accepted++;
  } finally { player.free(); }
}
function parse(text, constructor) {
  let player;
  try { player = constructor(text); } catch { rejected++; return false; }
  check(player);
  return true;
}
const constructors = [text => Replay.fromPortableJson(text), text => Replay.fromAsciicast(text)];
const directory = new URL('./corpus/wasm_replay/', import.meta.url);
for (const name of readdirSync(directory).sort()) {
  const seed = readFileSync(new URL(name, directory));
  assert(seed.length <= 16384);
  const text = seed.toString('utf8');
  for (const [index, constructor] of constructors.entries()) {
    const success = parse(text, constructor);
    if ((name === 'portable' && index === 0) || (name === 'asciicast' && index === 1)) {
      assert(success, name + ' seed must import');
    }
  }
  if (name === 'portable') {
    const recording = JSON.parse(text);
    for (const invalid of [
      { ...recording, initial_size: { ...recording.initial_size, columns: 0 } },
      { ...recording, initial_size: { ...recording.initial_size, columns: 65535, rows: 65535 } },
      { ...recording, events: recording.events.toReversed() },
      { ...recording, events: [] },
    ]) assert.throws(() => Replay.fromPortableJson(JSON.stringify(invalid)));
  }
  if (name === 'asciicast') {
    for (const suffix of ['[-1,"o","bad"]', '[0,"r","0x8"]', '[0,"o",4]']) {
      assert.throws(() => Replay.fromAsciicast('{"version":2,"width":32,"height":8}\n' + suffix));
    }
  }
  for (let index = 0; index < count; index++) {
    const changed = Buffer.from(seed);
    if (changed.length) changed[(index * 31) % changed.length] ^= 1 << (index % 8);
    for (const constructor of constructors) parse(changed.toString('utf8'), constructor);
  }
}
assert(accepted >= 2, 'valid portable and asciicast seeds must reach replay');
assert(rejected > 0, 'malformed data must reach rejection paths');
console.log(JSON.stringify({ result: 'passed', accepted, rejected, mutationsPerSeed: count }));
