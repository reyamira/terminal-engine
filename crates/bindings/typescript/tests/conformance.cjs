'use strict';
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { resolve } = require('node:path');
const te = require(process.env.TERMINAL_ENGINE_NODE_PACKAGE || '..');
const path = process.env.TERMINAL_ENGINE_CONFORMANCE_FIXTURE || resolve(__dirname, '../../conformance/local-pty.tsv');
const fixture = {};
const vectors = [];
for (const line of readFileSync(path, 'utf8').trimEnd().split('\n')) {
  const [key, value, input, exitCode] = line.split('\t');
  if (key === 'vector') vectors.push({ id: value, input, exitCode: Number(exitCode) });
  else fixture[key] = value;
}
assert.equal(fixture.schema, '1');
const code = expected => error => error instanceof te.BindingError && error.tag === expected;
const key = (text, enter = false) => new te.KeyInput({
  action: te.KeyAction.Press, physical_key: enter ? te.PhysicalKey.Enter : te.PhysicalKey.Unidentified,
  modifiers: 0, consumed_modifiers: 0, unshifted_codepoint: null, text, composing: false,
});
async function main() {
  const results = [];
  for (const vector of vectors) {
    const owned = [];
    const own = value => { owned.push(value); return value; };
    const result = async operation => own(await operation).result();
    const session = await te.Session.spawn_with_options(new te.SpawnOptions({
      program: '/bin/sh', arguments: ['-c', fixture.script],
      columns: Number(fixture.columns), rows: Number(fixture.rows), working_directory: null,
      environment: { BINDING_TITLE: fixture.title, BINDING_LITERAL: fixture.literal, BINDING_EXIT_CODE: String(vector.exitCode) },
      inherit_environment: true,
    }), null);
    let compared;
    try {
      const ready = await result(session.wait_text('ready', 2000));
      assert(ready.text.includes('value:' + fixture.literal));
      await assert.rejects(te.Condition.from_json('{'), code('InvalidCondition'));
      await assert.rejects(session.send(Buffer.from('rejected'), new te.RevisionGuard({
        frame: ready.revision + 1n, output: null, signal: null,
      })), code('StaleRevision'));
      await session.resize(Number(fixture.resizedColumns), Number(fixture.resizedRows));
      const typed = own(await session.key(key(fixture.typedPrefix), null));
      await session.paste(Buffer.from(fixture.paste), null);
      const receipt = own(await session.send(Buffer.from(vector.input), null));
      const enter = own(await session.key(key('', true), null));
      const exited = await result(session.wait_exit(2000));
      const received = fixture.typedPrefix + fixture.paste + vector.input;
      assert(exited.text.includes('received:' + received));
      assert.equal(exited.exit_code, vector.exitCode);
      assert.equal(exited.columns, Number(fixture.resizedColumns));
      assert.equal(exited.rows, Number(fixture.resizedRows));
      const start = await receipt.start(), end = await receipt.end();
      const enterStart = await enter.start(), enterEnd = await enter.end();
      assert.equal(start, BigInt(Buffer.byteLength(fixture.typedPrefix + fixture.paste)));
      assert.equal(end - start, BigInt(Buffer.byteLength(vector.input)));
      assert.equal(enterStart, end);
      assert.equal(enterEnd - enterStart, 1n);
      assert.equal(await receipt.session_id(), ready.session_id);
      assert.equal(await typed.session_id(), ready.session_id);
      const delivery = await session.input_delivery(receipt);
      assert.equal(delivery.state.tag, 'Delivered');
      assert.equal(delivery.delivered_bytes, end - start);
      compared = {
        id: vector.id, received, exitCode: exited.exit_code, columns: exited.columns, rows: exited.rows,
        receiptStart: Number(start), receiptBytes: Number(end - start),
        keyBytes: Number(enterEnd - enterStart), deliveredBytes: Number(delivery.delivered_bytes),
        errors: ['invalid_condition', 'stale_revision', 'closed'],
      };
    } finally {
      try { await session.shutdown(); } finally {
        try {
          await assert.rejects(session.observe(), code('Closed'));
        } finally {
          for (const object of owned.reverse()) await object.dispose();
          await session.dispose();
        }
      }
    }
    results.push(compared);
  }
  console.log('CONFORMANCE_JSON=' + JSON.stringify(results));
}
main().catch(error => { console.error(error); process.exitCode = 1; });
