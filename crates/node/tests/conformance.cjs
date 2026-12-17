'use strict';
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { resolve } = require('node:path');
const { Session, EngineError } = require(process.env.TERMINAL_ENGINE_NODE_PACKAGE || '..');
const path = process.env.TERMINAL_ENGINE_CONFORMANCE_FIXTURE || resolve(__dirname, '../../bindings/conformance/local-pty.tsv');
const fixture = {};
const vectors = [];
for (const line of readFileSync(path, 'utf8').trimEnd().split('\n')) {
  const [key, value, input, exitCode] = line.split('\t');
  if (key === 'vector') vectors.push({ id: value, input, exitCode: Number(exitCode) });
  else fixture[key] = value;
}
assert.equal(fixture.schema, '1');
const code = expected => error => error instanceof EngineError && error.code === expected;
async function main() {
  const results = [];
  for (const vector of vectors) {
    const session = await Session.spawn({
      program: '/bin/sh', arguments: ['-c', fixture.script],
      columns: Number(fixture.columns), rows: Number(fixture.rows),
      environment: { BINDING_TITLE: fixture.title, BINDING_LITERAL: fixture.literal, BINDING_EXIT_CODE: String(vector.exitCode) },
    });
    let result;
    try {
      const ready = await session.waitText('ready', 2000);
      assert(ready.text.includes('value:' + fixture.literal));
      await assert.rejects(session.wait('{', 100), code('INVALID_CONDITION'));
      await assert.rejects(session.send(Buffer.from('rejected'), { frame: ready.revision + 1n }), code('STALE_REVISION'));
      await session.resize(Number(fixture.resizedColumns), Number(fixture.resizedRows));
      const typed = await session.key(fixture.typedPrefix);
      await session.paste(Buffer.from(fixture.paste));
      const receipt = await session.send(Buffer.from(vector.input));
      const enter = await session.key('', true);
      const exited = await session.waitExit(2000);
      const received = fixture.typedPrefix + fixture.paste + vector.input;
      assert(exited.text.includes('received:' + received));
      assert.equal(exited.exitCode, vector.exitCode);
      assert.equal(exited.columns, Number(fixture.resizedColumns));
      assert.equal(exited.rows, Number(fixture.resizedRows));
      assert.equal(receipt.start, BigInt(Buffer.byteLength(fixture.typedPrefix + fixture.paste)));
      assert.equal(receipt.end - receipt.start, BigInt(Buffer.byteLength(vector.input)));
      assert.equal(enter.start, receipt.end);
      assert.equal(enter.end - enter.start, 1n);
      assert.equal(receipt.sessionId, ready.sessionId);
      assert.equal(typed.sessionId, ready.sessionId);
      const delivery = await session.inputDelivery(receipt);
      assert.equal(delivery.state, 'delivered');
      assert.equal(delivery.deliveredBytes, receipt.end - receipt.start);
      result = {
        id: vector.id, received, exitCode: exited.exitCode, columns: exited.columns, rows: exited.rows,
        receiptStart: Number(receipt.start), receiptBytes: Number(receipt.end - receipt.start),
        keyBytes: Number(enter.end - enter.start), deliveredBytes: Number(delivery.deliveredBytes),
        errors: ['invalid_condition', 'stale_revision', 'closed'],
      };
    } finally {
      await session.shutdown();
    }
    await assert.rejects(session.observe(), code('CLOSED'));
    results.push(result);
  }
  console.log('CONFORMANCE_JSON=' + JSON.stringify(results));
}
main().catch(error => { console.error(error); process.exitCode = 1; });
