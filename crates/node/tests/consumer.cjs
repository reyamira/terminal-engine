'use strict';
const assert = require('node:assert/strict');
const { setTimeout: delay } = require('node:timers/promises');
const { Session, EngineError } = require(process.env.TERMINAL_ENGINE_NODE_PACKAGE || '..');
const code = expected => error => error instanceof EngineError && error.code === expected;

async function main() {
  await assert.rejects(Session.spawn({ program: '/bin/sh', columns: -1 }), code('INVALID_INPUT'));
  await assert.rejects(Session.spawn({ program: '/definitely/missing/terminal-engine-command' }), code('IO'));
  const session = await Session.spawn({
    program: '/bin/sh',
    arguments: ['-c', "printf 'ready\n'; IFS= read -r line; printf 'received:%s\n' \"$line\"; exit 7"],
    outputLimit: 65536,
  });
  try {
    const ready = await session.waitText('ready', 2000);
    assert.equal(typeof ready.revision, 'bigint');
    assert.equal(typeof ready.outputRevision, 'bigint');
    assert.equal(typeof ready.signalRevision, 'bigint');
    await assert.rejects(session.wait('{', 100), code('INVALID_CONDITION'));
    await assert.rejects(session.send(Buffer.from('not-admitted'), { frame: ready.revision + 1n }), code('STALE_REVISION'));
    await assert.rejects(session.send(Buffer.from('not-admitted'), { frame: 1n << 64n }), code('INVALID_INPUT'));
    await assert.rejects(session.resize(0x100000001, 24), code('INVALID_INPUT'));
    const aborted = new AbortController();
    aborted.abort();
    await assert.rejects(session.waitText('absent', 1000, { signal: aborted.signal }), code('CANCELLED'));
    const cancel = new AbortController();
    const waiting = session.waitText('absent', 1000, { signal: cancel.signal });
    const rejected = assert.rejects(waiting, code('CANCELLED'));
    setImmediate(() => cancel.abort());
    await rejected;
    let eventLoopWorked = false;
    const tick = delay(0).then(() => { eventLoopWorked = true; });
    await assert.rejects(session.waitText('absent', 25), code('TIMED_OUT'));
    assert.equal(eventLoopWorked, true);
    await tick;
    await session.resize(103, 31);
    const resized = await session.observe();
    assert.equal(resized.columns, 103);
    assert.equal(resized.rows, 31);
    const input = Buffer.from('雪🙂é café\n');
    const admission = session.send(input);
    input.fill(0);
    const receipt = await admission;
    assert.equal(receipt.sessionId, ready.sessionId);
    assert.equal(receipt.start, 0n);
    assert.equal(receipt.end, BigInt(input.length));
    const exited = await session.waitExit(2000);
    assert.equal(exited.exitCode, 7);
    assert.equal(exited.alive, false);
    assert.equal(exited.outputDrained, true);
    assert.match(exited.text, /received:雪🙂é café/);
    assert.deepEqual(await session.inputDelivery(receipt), {
      acceptedBytes: BigInt(input.length), deliveredBytes: BigInt(input.length), state: 'delivered',
    });
    const events = await session.takeEvents();
    assert(events.some(event => event.kind === 'exit' && event.exitCode === 7));
    assert(events.some(event => event.kind === 'drained'));
    const raw = Buffer.concat(events.filter(event => event.kind === 'output').map(event => event.bytes));
    assert.match(raw.toString(), /received:雪🙂é café/);
    for (let i = 1; i < events.length; i++) assert(events[i].sequence > events[i - 1].sequence);
    assert.deepEqual(await session.takeEvents(), []);
  } finally {
    await session.shutdown();
  }
  await session.shutdown();
  await assert.rejects(session.observe(), code('CLOSED'));

  const live = await Session.spawn({ program: '/bin/sh', arguments: ['-c', 'printf ready; read line'] });
  try {
    await live.waitText('ready', 2000);
    const waiting = assert.rejects(live.waitText('absent', 2000), error =>
      error instanceof EngineError && ['CLOSED', 'CANCELLED'].includes(error.code));
    await live.shutdown();
    await waiting;
  } finally {
    await live.shutdown();
  }
  const environment = await Session.spawn({
    program: '/bin/sh',
    arguments: ['-c', 'printf "%s|%s" "$PWD" "$NODE_LITERAL"'],
    workingDirectory: __dirname,
    environment: { NODE_LITERAL: '$literal; not-a-command' },
    inheritEnvironment: false,
  });
  try {
    const exited = await environment.waitExit(2000);
    assert(exited.text.includes(__dirname + '|$literal; not-a-command'));
    assert.equal(exited.exitCode, 0);
  } finally {
    await environment.shutdown();
  }

  const overflow = await Session.spawn({ program: '/bin/sh', arguments: ['-c', 'printf abcdef'], outputLimit: 1 });
  try {
    const exited = await overflow.waitExit(2000);
    assert.match(exited.text, /abcdef/);
    await assert.rejects(overflow.takeEvents(), code('OUTPUT_OVERFLOW'));
  } finally {
    await overflow.shutdown();
  }
  await assert.rejects(Session.spawn({
    program: '/bin/sh', terminal: { semanticCapture: 'full' },
  }), code('INVALID_INPUT'));
  await assert.rejects(Session.spawn({
    program: '/bin/sh', owner: { mailboxCapacity: 1n << 64n },
  }), code('INVALID_INPUT'));
  const policySession = await Session.spawn({
    program: '/bin/sh',
    arguments: ['-c', 'stty -echo -icanon min 1 time 0; printf reply-ready; dd bs=1 count=5 2>/dev/null'],
    terminal: { replyPolicy: 'host_managed', titleReportEnabled: false, imageStorageLimit: 4096n },
    retention: { commandCapacity: 3n, timelineCapacity: 17n },
    owner: { mailboxCapacity: 8n, requestsPerTurn: 3n, requestTimeBudgetMs: 1n },
    pendingOperationLimit: 2n,
  });
  try {
    const configuration = await policySession.effectiveConfiguration();
    assert.equal(configuration.terminal.replyPolicy, 'host_managed');
    assert.equal(configuration.terminal.titleReportEnabled, false);
    assert.equal(configuration.terminal.imageStorageLimit, 4096n);
    assert.equal(configuration.terminal.imageFileAccess, false);
    assert.equal(configuration.terminal.imageTempFileAccess, false);
    assert.equal(configuration.terminal.imageSharedMemoryAccess, false);
    assert.equal(configuration.retention.commandCapacity, 3n);
    assert.equal(configuration.retention.timelineCapacity, 17n);
    assert.equal(configuration.owner.mailboxCapacity, 8n);
    assert.equal(configuration.owner.requestsPerTurn, 3n);
    assert.equal(configuration.owner.requestTimeBudgetMs, 1n);
    assert.equal(configuration.pendingOperationLimit, 2n);
    await policySession.waitText('reply-ready', 2000);
    const reply = Buffer.from('hello');
    const submitted = policySession.submitHostReply(reply);
    reply.fill(0);
    await submitted;
    const final = await policySession.waitExit(2000);
    assert.match(final.text, /reply-readyhello/);
  } finally {
    await policySession.shutdown();
  }
  console.log('Node PTY consumer passed');
}
main().catch(error => { console.error(error); process.exitCode = 1; });
