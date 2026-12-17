'use strict';
const assert = require('node:assert/strict');
const addon = require(process.argv[2]);

async function main() {
  const input = Buffer.from('native-λ\n');
  const work = addon.run('/bin/sh', input);
  assert(work instanceof Promise);
  // The addon must own input before JS can mutate it during native work.
  input.fill(0);
  const result = await work;
  assert.equal(typeof result.revision, 'bigint');
  assert.equal(typeof result.inputStart, 'bigint');
  assert.equal(typeof result.inputEnd, 'bigint');
  assert.equal(result.inputEnd - result.inputStart, BigInt(Buffer.byteLength('native-λ\n')));
  assert.match(result.text, /GOT:native-λ/);
  assert.match(result.text, /31 100/);
  assert.equal(result.columns, 100);
  assert.equal(result.rows, 31);
  assert.equal(result.exitCode, 7);
  assert.equal(result.alive, false);
  assert.equal(result.outputDrained, true);
  await assert.rejects(addon.run('/no-such-terminal-engine-interop-program', Buffer.from('x\n')),
                       error => error.status === 1 && error.message.length > 0);
  assert.throws(() => addon.run('/bin/sh\0ignored', Buffer.from('x\n')), /NUL/);
  assert.throws(() => addon.run('/bin/sh', Buffer.from('missing newline')), /newline/);
  console.log('Node-API consumer: Promise, real PTY, owned input, UTF-8, BigInt, resize, exit and errors passed');
}
main().catch(error => { console.error(error); process.exitCode = 1; });
