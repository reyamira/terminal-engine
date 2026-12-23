'use strict';
const assert = require('node:assert/strict');
const { setTimeout: delay } = require('node:timers/promises');
const te = require(process.env.TERMINAL_ENGINE_NODE_PACKAGE || '..');
const code = expected => error => error instanceof te.BindingError && error.tag === expected;
const engine = category => error => code('Engine')(error) && error.value.category.tag === category;
const options = fields => new te.SpawnOptions({
  program: '/bin/sh', arguments: [], columns: 80, rows: 24, working_directory: null,
  environment: {}, inherit_environment: true, ...fields,
});
const guard = frame => new te.RevisionGuard({ frame, output: null, signal: null });
const terminal = fields => new te.TerminalSettings({
  semantic_capture: te.SemanticCapture.Metadata, reply_policy: te.ReplyPolicy.Native, ...fields,
});

async function main() {
  const resources = [];
  const own = value => { resources.push(value); return value; };
  const wait = async (operation, settings) => te.waitResult(own(await operation), settings);
  const spawn = (fields, listener = null) => te.Session.spawn_with_options(options(fields), listener);
  const close = async session => {
    try { await session.shutdown(); } finally { await session.dispose(); }
  };
  try {
    await assert.rejects(spawn({ columns: -1 }), RangeError);
    await assert.rejects(spawn({ program: '/definitely/missing/terminal-engine-command' }), engine('Io'));
    const events = new te.EventCollector(65536);
    const session = own(await spawn({
      arguments: ['-c', "printf 'ready\n'; IFS= read -r line; printf 'received:%s\n' \"$line\"; exit 7"],
    }, events));
    try {
      const ready = await wait(session.wait_text('ready', 2000));
      assert.equal(typeof ready.revision, 'bigint');
      assert.equal(typeof ready.output_revision, 'bigint');
      assert.equal(typeof ready.signal_revision, 'bigint');
      await assert.rejects(te.Condition.from_json('{'), code('InvalidCondition'));
      await assert.rejects(session.send(Buffer.from('not-admitted'), guard(ready.revision + 1n)), code('StaleRevision'));
      await assert.rejects(session.send(Buffer.from('not-admitted'), guard(1n << 64n)), RangeError);
      await assert.rejects(session.resize(0x100000001, 24), RangeError);
      const aborted = new AbortController();
      aborted.abort();
      await assert.rejects(wait(session.wait_text('absent', 1000), { signal: aborted.signal }), code('Cancelled'));
      const cancel = new AbortController();
      const waiting = wait(session.wait_text('absent', 1000), { signal: cancel.signal });
      const rejected = assert.rejects(waiting, code('Cancelled'));
      setImmediate(() => cancel.abort());
      await rejected;
      let eventLoopWorked = false;
      const tick = delay(0).then(() => { eventLoopWorked = true; });
      await assert.rejects(wait(session.wait_text('absent', 25)), code('TimedOut'));
      assert.equal(eventLoopWorked, true);
      await tick;
      await session.resize(103, 31);
      const resized = await session.observe();
      assert.equal(resized.columns, 103);
      assert.equal(resized.rows, 31);
      const input = Buffer.from('雪🙂é café\n');
      const admission = session.send(input, null);
      input.fill(0);
      const receipt = own(await admission);
      assert.equal(await receipt.session_id(), ready.session_id);
      assert.equal(await receipt.start(), 0n);
      assert.equal(await receipt.end(), BigInt(input.length));
      const exited = await wait(session.wait_exit(2000));
      assert.equal(exited.exit_code, 7);
      assert.equal(exited.alive, false);
      assert.equal(exited.output_drained, true);
      assert.match(exited.text, /received:雪🙂é café/);
      const delivery = await session.input_delivery(receipt);
      assert.equal(delivery.accepted_bytes, BigInt(input.length));
      assert.equal(delivery.delivered_bytes, BigInt(input.length));
      assert.equal(delivery.state.tag, 'Delivered');
      const collected = await events.take();
      assert(collected.some(({ event }) => event.tag === 'Exit' && event.code === 7));
      assert(collected.some(({ event }) => event.tag === 'Drained'));
      const raw = Buffer.concat(collected.filter(({ event }) => event.tag === 'Output').map(({ event }) => event.bytes));
      assert.match(raw.toString(), /received:雪🙂é café/);
      for (let index = 1; index < collected.length; index++) assert(collected[index].sequence > collected[index - 1].sequence);
      assert.deepEqual(await events.take(), []);
    } finally { await session.shutdown(); }
    await session.shutdown();
    await assert.rejects(session.observe(), code('Closed'));
    await session.dispose();

    const live = await spawn({ arguments: ['-c', 'printf ready; read line'] });
    try {
      await wait(live.wait_text('ready', 2000));
      const waiting = assert.rejects(wait(live.wait_text('absent', 2000)), error =>
        error instanceof te.BindingError && ['Closed', 'Cancelled'].includes(error.tag));
      await live.shutdown();
      await waiting;
    } finally { await close(live); }

    const environment = await spawn({
      arguments: ['-c', 'printf "%s|%s" "$PWD" "$NODE_LITERAL"'], working_directory: __dirname,
      environment: { NODE_LITERAL: '$literal; not-a-command' }, inherit_environment: false,
    });
    try {
      const exited = await wait(environment.wait_exit(2000));
      assert(exited.text.includes(__dirname + '|$literal; not-a-command'));
      assert.equal(exited.exit_code, 0);
    } finally { await close(environment); }

    const overflow = new te.EventCollector(1);
    const flooded = await spawn({ arguments: ['-c', 'printf abcdef'] }, overflow);
    try {
      const exited = await wait(flooded.wait_exit(2000));
      assert.match(exited.text, /abcdef/);
      await assert.rejects(overflow.take(), te.EventOverflowError);
      await assert.rejects(overflow.take(), te.EventOverflowError);
      assert.match((await flooded.observe()).text, /abcdef/);
    } finally { await close(flooded); }
    await assert.rejects(spawn({ terminal: terminal({ semantic_capture: te.SemanticCapture.Full }) }), engine('InvalidInput'));
    await assert.rejects(spawn({ owner: new te.OwnerSettings({ mailbox_capacity: 1n << 64n }) }), RangeError);
    const policySession = await spawn({
      arguments: ['-c', 'stty -echo -icanon min 1 time 0; printf reply-ready; dd bs=1 count=5 2>/dev/null'],
      terminal: terminal({ reply_policy: te.ReplyPolicy.HostManaged, title_report_enabled: false, image_storage_limit: 4096n }),
      retention: new te.RetentionSettings({ command_capacity: 3n, timeline_capacity: 17n }),
      owner: new te.OwnerSettings({ mailbox_capacity: 8n, requests_per_turn: 3n, request_time_budget_ms: 1n }),
      pending_operation_limit: 2n,
    });
    try {
      const configuration = await policySession.effective_configuration();
      assert.equal(configuration.terminal.reply_policy.tag, 'HostManaged');
      assert.equal(configuration.terminal.title_report_enabled, false);
      assert.equal(configuration.terminal.image_storage_limit, 4096n);
      assert.equal(configuration.terminal.image_file_access, false);
      assert.equal(configuration.terminal.image_temp_file_access, false);
      assert.equal(configuration.terminal.image_shared_memory_access, false);
      assert.equal(configuration.retention.command_capacity, 3n);
      assert.equal(configuration.retention.timeline_capacity, 17n);
      assert.equal(configuration.owner.mailbox_capacity, 8n);
      assert.equal(configuration.owner.requests_per_turn, 3n);
      assert.equal(configuration.owner.request_time_budget_ms, 1n);
      assert.equal(configuration.pending_operation_limit, 2n);
      await wait(policySession.wait_text('reply-ready', 2000));
      const reply = Buffer.from('hello');
      const submitted = policySession.submit_host_reply(reply);
      reply.fill(0);
      await submitted;
      const final = await wait(policySession.wait_exit(2000));
      assert.match(final.text, /reply-readyhello/);
    } finally { await close(policySession); }
    console.log('Node PTY consumer passed');
  } finally {
    for (const value of resources.reverse()) await value.dispose();
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
