import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { once } from 'node:events';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { setFlagsFromString } from 'node:v8';
import { runInNewContext } from 'node:vm';
import { Worker, isMainThread, parentPort, workerData } from 'node:worker_threads';
import * as te from '@terminal-engine/native';

// The public API hides handles. The raw bridge shows which handles the process registry still holds.
interface RawBridge {
  call(method: string, bytes: Buffer): Promise<{ status: number; data: Buffer }>;
  release(handle: bigint): Promise<{ status: number; data: Buffer }>;
}
const raw: RawBridge = require('@terminal-engine/native/native/bridge.node');

const resources: te.NativeObject[] = [];
function own<T extends te.NativeObject>(value: T): T { resources.push(value); return value; }
function required(name: string): string {
  const value = process.env[name];
  assert(value, `Missing ${name}`);
  return value;
}
async function denied(action: () => Promise<unknown>): Promise<void> {
  await assert.rejects(action, error => error instanceof te.RemoteError && error.tag === 'Denied');
}
async function parity(): Promise<void> {
  const expected = JSON.parse(readFileSync(process.argv[3], 'utf8'));
  assert.deepEqual(te.sdkSchema, expected);
  for (const name of Object.keys(expected.types)) assert(Reflect.get(te, name), `Missing type ${name}`);
  for (const method of expected.methods) {
    const owner = method.owner ? Reflect.get(te, method.owner) : te;
    const target = method.owner && !method.static ? Reflect.get(owner, 'prototype') : owner;
    assert.equal(typeof Reflect.get(target, method.name), 'function', `Missing ${method.owner ?? 'global'}.${method.name}`);
  }
  assert.match(await te.native_build_info(), /./);
}
async function local(): Promise<void> {
  const events: { sequence: bigint; event: te.Event }[] = [];
  const session = own(await te.Session.spawn('/bin/sh', ['-c', "stty -echo; printf 'ready\\n'; while IFS= read -r line; do [ \"$line\" = quit ] && exit 7; printf 'reply:%s\\n' \"$line\"; done"], 80, 24, {
    on_event(sequence, event) { events.push({ sequence, event }); },
  }));
  try {
    const ready = own(await session.wait_text('ready', 3000));
    assert((await ready.result()).text.includes('ready'));
    const receipt = own(await session.send(Buffer.from('typescript\n'), null));
    assert.equal(await receipt.end() - await receipt.start(), 11n);
    const reply = own(await session.wait_text('reply:typescript', 3000));
    assert((await reply.result()).text.includes('reply:typescript'));
    await session.resize(91, 29);
    const observation = await session.observe();
    assert.equal(observation.columns, 91);
    assert.equal(observation.rows, 29);
    assert.equal(typeof observation.revision, 'bigint');
    const view = own(await session.observer_view());
    // An observer owns its own revision; it does not use the session frame revision.
    assert(await view.revision() > 0n);
    assert((await view.read('viewport', 'plain')).includes('reply:typescript'));
    const controller = own(await view.controller());
    await controller.set_input_owned(false);
    await assert.rejects(() => te.Condition.from_json('{'), error => error instanceof te.BindingError);
    const pending = own(await session.wait_text('never-emitted-token', 30000));
    const result = assert.rejects(() => pending.result(), error => error instanceof te.BindingError && error.tag === 'Cancelled');
    // This call must run while result blocks. Dedicated native threads avoid pool starvation.
    await pending.cancel();
    await result;
    const timeout = own(await session.wait_text('also-never-emitted', 1));
    await assert.rejects(() => timeout.result(), error => error instanceof te.BindingError && error.tag === 'TimedOut');
    const quit = own(await session.send(Buffer.from('quit\n'), null));
    assert(await quit.end() > await quit.start());
    const exit = own(await session.wait_exit(3000));
    const final = await exit.result();
    assert.equal(final.exit_code, 7);
    assert.equal(final.output_drained, true);
  } finally { await session.shutdown(); }
  // The output callback must deliver owned bytes, including callbacks queued during shutdown.
  await new Promise<void>(resolve => setImmediate(resolve));
  assert(events.some(({ event }) => event.tag === 'Output' && Buffer.from(event.bytes).includes(Buffer.from('ready'))));
  assert(events.every((event, index) => !index || event.sequence > events[index - 1].sequence));
  await assert.rejects(() => te.Session.spawn('/terminal-engine-not-a-program', [], 80, 24, {
    on_event(sequence, event) { events.push({ sequence, event }); },
  }), error => error instanceof te.BindingError);
}
async function until(done: () => Promise<boolean>, failure: string): Promise<void> {
  const deadline = Date.now() + 20_000;
  // Garbage collection and native teardown have no completion event.
  while (!await done()) {
    assert(Date.now() < deadline, failure);
    await delay(10);
  }
}
/** Allocate and release one handle. IDs are sequential and never reused. */
async function nextHandle(): Promise<bigint> {
  const result = await raw.call('DeviceAppKey.generate', Buffer.alloc(0));
  assert.equal(result.status, 0);
  const handle = result.data.readBigUInt64LE();
  assert.equal((await raw.release(handle)).status, 0);
  return handle;
}
function handlesAfter(first: bigint, count: number): bigint[] {
  return Array.from({ length: count }, (_, index) => first + BigInt(index + 1));
}
/** Find registered handles without using them: no local proof object has this receiver type. */
async function liveHandles(handles: bigint[]): Promise<bigint[]> {
  const live: bigint[] = [];
  for (const handle of handles) {
    const bytes = Buffer.alloc(8);
    bytes.writeBigUInt64LE(handle);
    // A shutdown method also works while ordinary call slots are full.
    const result = await raw.call('DeviceTarget.shutdown', bytes);
    assert.equal(result.status, 2);
    const message = result.data.toString('utf8');
    if (message.includes('incorrect handle type')) live.push(handle);
    else assert.match(message, /unknown or released handle/);
  }
  return live;
}
// A separate frame, so the caller holds no hidden reference to the last key.
async function generateKeys(keys: te.DeviceAppKey[], count: number): Promise<void> {
  while (keys.length < count) keys.push(await te.DeviceAppKey.generate());
}
async function saturatedFinalizers(): Promise<void> {
  setFlagsFromString('--expose-gc');
  const collect: () => void = runInNewContext('gc');
  const session = own(await te.Session.spawn_with_options(new te.SpawnOptions({
    program: '/bin/cat', arguments: [], columns: 80, rows: 24, working_directory: null,
    environment: {}, inherit_environment: true, pending_operation_limit: 56n,
  }), null));
  try {
    const waits: te.WaitOperation[] = [];
    while (waits.length < 56) waits.push(own(await session.wait_text('never-emitted-token', 60_000)));
    // More abandoned objects than all call slots, including the reserved ones.
    const handles = handlesAfter(await nextHandle(), 100);
    const keys: te.DeviceAppKey[] = [];
    await generateKeys(keys, handles.length);
    const results = waits.map(wait => assert.rejects(wait.result(), error => error instanceof te.BindingError && error.tag === 'Cancelled'));
    await assert.rejects(te.native_build_info(), /concurrent call limit/);
    assert.equal((await liveHandles(handles)).length, handles.length);
    keys.length = 0;
    await until(async () => { collect(); return !(await liveHandles(handles)).length; }, 'Saturated finalizers leaked handles');
    // The releases must not have waited for a free call slot.
    await assert.rejects(te.native_build_info(), /concurrent call limit/);
    for (const wait of waits) await wait.cancel();
    await Promise.all(results);
  } finally { await session.shutdown(); }
}
async function eventOverflow(reported: boolean): Promise<void> {
  const directory = mkdtempSync(join(tmpdir(), 'terminal-engine-'));
  const flooded = join(directory, 'flooded');
  execFileSync('mkfifo', [flooded]);
  const size = 12 * 1024 * 1024;
  const spans: { first: bigint; last: bigint; events: bigint }[] = [];
  const tags: string[] = [];
  const warnings: (string | undefined)[] = [];
  const onWarning = (warning: Error) => { warnings.push((warning as NodeJS.ErrnoException).code); };
  process.on('warning', onWarning);
  let received = 0n;
  let discarded = 0n;
  let gaps = 0;
  let finish!: () => void;
  const drained = new Promise<void>(resolve => { finish = resolve; });
  const listener: te.EventListener = {
    on_event(sequence, event) {
      spans.push({ first: sequence, last: sequence, events: 1n });
      tags.push(event.tag);
      if (event.tag === 'Output') received += BigInt(event.bytes.length);
      if (event.tag === 'Drained') finish();
    },
  };
  if (reported) listener.on_overflow = gap => {
    gaps++;
    discarded += gap.output_bytes;
    spans.push({ first: gap.first_sequence, last: gap.last_sequence, events: gap.events });
  };
  try {
    const script = 'stty -echo; printf ready; read -r _; head -c "$1" /dev/zero | tr "\\0" x; echo done > "$2"; read -r _';
    const session = own(await te.Session.spawn('/bin/sh', ['-c', script, 'sh', String(size), flooded], 80, 24, listener));
    try {
      await own(await session.wait_text('ready', 5000)).result();
      own(await session.send(Buffer.from('\n'), null));
      // Block JavaScript until the child has written everything. The native owner must keep reading.
      execFileSync('cat', [flooded], { timeout: 30_000 });
      own(await session.send(Buffer.from('\n'), null));
      await own(await session.wait_exit(5000)).result();
    } finally { await session.shutdown(); }
    await drained;
    // Node emits process warnings after the current callback.
    await new Promise<void>(resolve => setImmediate(resolve));
    assert.equal(tags.filter(tag => tag === 'Exit').length, 1);
    assert.equal(tags.filter(tag => tag === 'Drained').length, 1);
    if (reported) {
      assert(gaps > 0, 'The flood did not overflow the queue');
      // Every byte and sequence is either delivered or reported.
      assert.equal(received + discarded, BigInt('ready'.length + size));
      let next = 1n;
      for (const span of spans) {
        assert.equal(span.first, next);
        assert.equal(span.events, span.last - span.first + 1n);
        next = span.last + 1n;
      }
    } else assert(warnings.includes('TERMINAL_ENGINE_EVENT_OVERFLOW'), 'The queue overflowed silently');
  } finally {
    process.off('warning', onWarning);
    rmSync(directory, { recursive: true });
  }
}
const burst = 8;
/** Own native objects in a Worker that never yields again. The main thread terminates it. */
async function abandonObjects(scenario: string): Promise<void> {
  const listener: te.EventListener = { on_event() {} };
  if (scenario === 'delivered') {
    const session = await te.Session.spawn('yes', [], 80, 24, listener);
    const wait = await session.wait_text('never-emitted-token', 600_000);
    const controller = await session.interactive_controller();
    await controller.set_input_owned(true);
    await controller.focus(true);
    // This borrows its handle during teardown. Its result has no handle.
    void wait.result();
    // This returns a token inside a record and an enum. JavaScript never receives it.
    void controller.request_paste();
  } else {
    for (let index = 0; index < burst; index++) void te.Session.spawn('yes', [], 80, 24, listener);
  }
  parentPort!.postMessage('blocked');
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0);
}
async function workerTeardown(): Promise<void> {
  let first = await nextHandle();
  // Session, wait, controller and the undelivered nested paste token.
  const handles = handlesAfter(first, 4);
  const delivered = new Worker(__filename, { workerData: 'delivered' });
  await once(delivered, 'message');
  await until(async () => (await liveHandles(handles)).length === handles.length, 'The Worker did not create its objects');
  await delivered.terminate();
  await until(async () => !(await liveHandles(handles)).length, 'Worker teardown leaked delivered or nested handles');

  first = await nextHandle();
  const inFlight = new Worker(__filename, { workerData: 'in-flight' });
  await once(inFlight, 'message');
  await inFlight.terminate();
  // Calls can finish after termination. Count allocations to know that each one has.
  let markers = 0;
  await until(async () => {
    markers++;
    const allocated = Number(await nextHandle() - first) - markers;
    return allocated === burst && !(await liveHandles(handlesAfter(first, burst + markers))).length;
  }, 'Worker teardown leaked results of calls in flight');
}
async function remote(): Promise<void> {
  const options = JSON.parse(required('TERMINAL_ENGINE_REMOTE_PROOF_OPTIONS'));
  const connect = async (value: { secret_key: number[]; host_id: string; direct_addresses: string[]; relay_url: string | null }) => own(await te.RemoteClient.connect(new te.RemoteOptions({ ...value, secret_key: Uint8Array.from(value.secret_key) })));
  const writer = await connect(options.writer);
  const reader = await connect(options.observer);
  try {
    const [session] = await writer.list_sessions();
    assert(session);
    await writer.attach(session);
    await reader.attach(session);
    await reader.observe();
    await denied(() => reader.claim());
    await denied(() => reader.semantic_snapshot());
    await writer.claim();
    const input = await writer.send(await te.remote_input_id(), Buffer.from('typescript-remote\n'));
    assert.equal(input.tag, 'Accepted');
    if (input.tag === 'Accepted') own(input.receipt);
    let observation = await writer.observe();
    const deadline = Date.now() + 4000;
    while (!observation.observation.text.includes('reply:typescript-remote')) {
      const remaining = deadline - Date.now();
      assert(remaining > 0, 'Remote output deadline');
      observation = await writer.watch(remaining);
    }
    const snapshot = await writer.semantic_snapshot();
    assert.equal(snapshot.cursor.session_id, session);
    const subscription = own(await writer.subscribe_semantic(null));
    assert((await subscription.next(3000)).snapshot);
    await subscription.cancel();
    await assert.rejects(() => subscription.next(1000), error => error instanceof te.RemoteError && error.tag === 'Closed');
    await writer.release();
  } finally { await reader.shutdown(); await writer.shutdown(); }
}
async function device(): Promise<void> {
  const endpoint = await te.device_endpoint_from_file(required('TE_DEVICE_ENDPOINT'));
  const writerKey = own(await te.DeviceAppKey.from_bytes(Buffer.from(required('TE_DEVICE_WRITER_KEY'), 'hex')));
  const readerKey = own(await te.DeviceAppKey.from_bytes(Buffer.from(required('TE_DEVICE_READER_KEY'), 'hex')));
  assert.equal((await writerKey.to_bytes()).byteLength, 32);
  const writer = own(await te.DeviceClient.connect(endpoint, writerKey));
  const reader = own(await te.DeviceClient.connect(endpoint, readerKey));
  try {
    const [session] = await writer.sessions(required('TE_DEVICE_HOST'));
    assert(session);
    assert((await reader.sessions(required('TE_DEVICE_HOST'))).some(item => item.session_id === session.session_id));
    await reader.sync(session);
    await denied(() => reader.claim(session));
    await writer.claim(session);
    const input = await writer.input(session, await te.remote_input_id(), Buffer.from('typescript-device\n'));
    assert.equal(input.tag, 'Accepted');
    if (input.tag === 'Accepted') own(input.receipt);
    let observation = await writer.sync(session);
    const deadline = Date.now() + 4000;
    while (!observation.observation.text.includes('typescript-device')) {
      const remaining = deadline - Date.now();
      assert(remaining > 0, 'Device output deadline');
      observation = await writer.watch(session, remaining);
    }
    assert((await reader.sync(session)).observation.text.includes('typescript-device'));
    const target = own(await writer.target(session));
    assert.equal((await target.session()).session_id, session.session_id);
    await target.sync();
    await writer.release(session);
  } finally { await reader.shutdown(); await writer.shutdown(); }
}
async function main(): Promise<void> {
  try {
    switch (process.argv[2]) {
      case 'local':
        await parity();
        await local();
        await saturatedFinalizers();
        await eventOverflow(true);
        await eventOverflow(false);
        await workerTeardown();
        break;
      case 'remote': await remote(); break;
      case 'device': await device(); break;
      default: throw new Error('Usage: proof.js local|remote|device SCHEMA');
    }
    console.log(`TypeScript ${process.argv[2]} proof passed`);
  } finally {
    for (const value of resources.reverse()) await value.dispose();
  }
}
// workerTeardown runs this file again in a Worker.
void (isMainThread ? main() : abandonObjects(workerData)).catch(error => { console.error(error); process.exitCode = 1; });
