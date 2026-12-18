'use strict';
const { join } = require('node:path');
const { existsSync } = require('node:fs');

const platform = process.platform;
const arch = process.arch;
const libc = platform === 'linux'
  ? (process.report.getReport().header.glibcVersionRuntime ? 'gnu' : 'musl') : undefined;
const target = [platform, arch, libc].filter(Boolean).join('-');
const supported = ['linux-x64-gnu', 'linux-arm64-gnu', 'linux-x64-musl', 'linux-arm64-musl', 'darwin-x64', 'darwin-arm64'];
if (!supported.includes(target)) throw new Error('Unsupported terminal-engine platform: ' + target);
const local = join(__dirname, 'terminal-engine.' + target + '.node');
let native;
if (existsSync(local)) native = require(local);
else {
  try { native = require('@terminal-engine/node-' + target); }
  catch (error) {
    throw new Error('Cannot load terminal-engine native package for ' + target + '. Install optional dependencies for this platform.', { cause: error });
  }
}
const expectedVersion = require('./package.json').version;
if (typeof native.nativeBuildInfo !== 'function') {
  throw new Error('Native terminal-engine library has no build metadata. Rebuild or reinstall matching ' + expectedVersion + ' packages.');
}
const nativeInfo = JSON.parse(native.nativeBuildInfo());
if (nativeInfo.engine_version !== expectedVersion ||
    JSON.stringify(nativeInfo.features) !== JSON.stringify(['local'])) {
  throw new Error('Native terminal-engine library does not match @terminal-engine/node ' + expectedVersion +
    '. Rebuild or reinstall matching JavaScript and native packages.');
}

class EngineError extends Error {
  constructor(code, message, options) {
    super(message, options);
    this.name = 'EngineError';
    this.code = code;
  }
}
function mapped(error) {
  if (error instanceof EngineError) return error;
  const match = /^([A-Z][A-Z_]+): ([\s\S]*)$/.exec(error.message);
  return match ? new EngineError(match[1], match[2], { cause: error }) : error;
}
async function call(action) {
  try { return await action(); } catch (error) { throw mapped(error); }
}
function integer(value, name, min, max) {
  if (!Number.isInteger(value) || value < min || value > max) {
    throw new EngineError('INVALID_INPUT', name + ' must be an integer from ' + min + ' through ' + max);
  }
  return value;
}
function bytes(value) {
  if (!(value instanceof Uint8Array)) throw new EngineError('INVALID_INPUT', 'input must be a Uint8Array');
  return Buffer.from(value.buffer, value.byteOffset, value.byteLength);
}
function unsigned(value, name) {
  if (value !== undefined && (typeof value !== 'bigint' || value < 0n || value > 0xffffffffffffffffn)) {
    throw new EngineError('INVALID_INPUT', name + ' must be an unsigned 64-bit BigInt');
  }
  return value;
}
function policy(value, counters) {
  if (value == null) return undefined;
  for (const field of counters) unsigned(value[field], field);
  return value;
}
function guard(value) {
  if (value == null) return undefined;
  for (const field of ['frame', 'output', 'signal']) unsigned(value[field], field);
  return value;
}

class Session {
  #native;
  constructor(handle) { this.#native = handle; }
  static async spawn(options) {
    const columns = integer(options.columns ?? 80, 'columns', 1, 65535);
    const rows = integer(options.rows ?? 24, 'rows', 1, 65535);
    const outputLimit = integer(options.outputLimit ?? 0, 'outputLimit', 0, 64 * 1024 * 1024);
    const handle = await call(() => native.LocalSession.spawn({
      program: options.program,
      arguments: options.arguments ?? [],
      columns, rows, outputLimit,
      workingDirectory: options.workingDirectory,
      environment: options.environment,
      inheritEnvironment: options.inheritEnvironment ?? true,
      terminal: policy(options.terminal, ['clipboardWriteMaxBytes', 'imageStorageLimit']),
      retention: policy(options.retention, ['commandCapacity', 'promptCapacity', 'signalCapacity', 'timelineCapacity']),
      owner: policy(options.owner, ['mailboxCapacity', 'requestsPerTurn', 'requestTimeBudgetMs']),
      pendingOperationLimit: unsigned(options.pendingOperationLimit, 'pendingOperationLimit'),
    }));
    return new Session(handle);
  }
  async send(input, revisionGuard) {
    const data = bytes(input);
    const expected = guard(revisionGuard);
    return call(() => this.#native.send(data, expected));
  }
  async key(text, enter = false, revisionGuard) {
    return call(() => this.#native.key(text, enter, guard(revisionGuard)));
  }
  async paste(input, revisionGuard) {
    const data = bytes(input);
    const expected = guard(revisionGuard);
    return call(() => this.#native.paste(data, expected));
  }
  async inputDelivery(receipt) { return call(() => this.#native.inputDelivery(receipt)); }
  async effectiveConfiguration() {
    const configuration = await call(() => this.#native.effectiveConfiguration());
    configuration.terminal.imageStorageLimit ??= null;
    return configuration;
  }
  async submitHostReply(input) {
    const data = bytes(input);
    return call(() => this.#native.submitHostReply(data));
  }
  async observe() { return call(() => this.#native.observe()); }
  async read(scope = 'viewport', format = 'plain') { return call(() => this.#native.read(scope, format)); }
  async resize(columns, rows) {
    integer(columns, 'columns', 1, 65535);
    integer(rows, 'rows', 1, 65535);
    return call(() => this.#native.resize(columns, rows));
  }
  async wait(conditionJson, timeoutMs, options = {}) {
    integer(timeoutMs, 'timeoutMs', 0, 0xffffffff);
    const signal = options.signal;
    if (signal?.aborted) throw new EngineError('CANCELLED', 'wait cancelled');
    let operation;
    const cancel = () => operation?.cancel();
    signal?.addEventListener('abort', cancel, { once: true });
    try {
      operation = await call(() => this.#native.beginWait(conditionJson, timeoutMs));
      if (signal?.aborted) operation.cancel();
      return await call(() => operation.result());
    } finally {
      signal?.removeEventListener('abort', cancel);
    }
  }
  async waitText(text, timeoutMs, options) {
    if (typeof text !== 'string') throw new EngineError('INVALID_INPUT', 'text must be a string');
    return this.wait(JSON.stringify({ visible_text: text }), timeoutMs, options);
  }
  async waitExit(timeoutMs, options) { return this.wait('"exited"', timeoutMs, options); }
  async takeEvents() { return call(() => this.#native.takeEvents()); }
  async shutdown() { return call(() => this.#native.shutdown()); }
  async [Symbol.asyncDispose]() { await this.shutdown(); }
}
module.exports = { Session, EngineError };
