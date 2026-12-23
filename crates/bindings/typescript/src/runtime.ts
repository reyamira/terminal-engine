/// <reference lib="esnext.disposable" preserve="true" />
import { loadBridge, target } from './platform';

interface Field { name: string; type: string; default?: unknown }
interface Spec { kind: string; fields?: Field[]; variants?: { name: string; fields: Field[] }[] }
interface Method { owner: string | null; name: string; static: boolean; args: Field[]; return: string; error: string | null }
interface Schema { features: string[]; types: Record<string, Spec>; methods: Method[] }
interface NativeResult { status: number; data: Buffer }
// An undefined buffer reports a gap: the range, event count and output bytes that were discarded.
type EventCallback = (sequence: bigint, bytes: Buffer | undefined, last: bigint, events: bigint, outputBytes: bigint) => void;
interface Bridge {
  /** The npm target that this bridge was compiled for. */
  readonly target: string;
  /** False when an environment variable selected a replacement library. */
  readonly bundled: boolean;
  validate(schema: Buffer): NativeResult;
  buildInfo(): NativeResult;
  call(method: string, bytes: Buffer, layout?: string, listener?: EventCallback): Promise<NativeResult>;
  release(handle: bigint): Promise<NativeResult>;
  flush(): Promise<NativeResult>;
}
// The bridge negotiates the C ABI and resolves the required symbols when it loads.
const bridge = loadBridge() as Bridge;
let schema: Schema;
const methods = new Map<string, Method>();
// Methods whose results own handles. The bridge needs these layouts to track handles itself.
const layouts = new Map<string, string>();
interface Registration { prototype?: object; construct?: (fields: Record<string, unknown>) => unknown }
const constructors = new Map<string, Registration>();
/** The native SDK or its bridge failed, or does not match this package. */
export class InternalError extends Error {
  override readonly name: string = 'InternalError';
}
export class TypedError extends Error {
  readonly tag: string;
  constructor(name: string, value: { tag: string; [key: string]: unknown }) {
    super(`${name}.${value.tag}${'detail' in value ? ': ' + value.detail : ''}`);
    this.name = name;
    this.tag = value.tag;
    Object.assign(this, value);
  }
}
export function register(name: string, entry: Registration): void { constructors.set(name, entry); }
function record(value: unknown): Record<string, unknown> {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) throw new TypeError('Expected an SDK record');
  return value as Record<string, unknown>;
}
function checkBundledLibrary(features: string[]): void {
  const { version } = require('../package.json') as { version: string };
  const result = bridge.buildInfo();
  if (result.status) throw new InternalError(`Cannot identify the bundled SDK: ${result.data.toString('utf8')}`);
  const info = record(JSON.parse(new Reader(result.data).decode('String') as string));
  const same = Array.isArray(info.features) && info.features.length === features.length && features.every(name => (info.features as unknown[]).includes(name));
  if (info.engine_version !== version || !same) {
    throw new InternalError(`The bundled Terminal Engine library ${info.engine_version} (${info.features}) does not match @terminal-engine/node ${version} (${features}). Reinstall matching packages.`);
  }
}
/** Check the loaded library before any typed call. A replacement library can have another engine
 * version and additional methods, but must keep every feature, type and method of this package. */
export function configure(expected: Schema): void {
  if (bridge.target !== target) throw new InternalError(`The native bridge for ${bridge.target} does not match this ${target} runtime`);
  if (bridge.bundled) checkBundledLibrary(expected.features);
  const compatible = bridge.validate(Buffer.from(JSON.stringify(expected)));
  if (compatible.status) throw new InternalError(`Incompatible Terminal Engine library: ${compatible.data.toString('utf8')}`);
  schema = expected;
  for (const method of expected.methods) methods.set((method.owner ? method.owner + '.' : '') + method.name, method);
  for (const [key, method] of methods) {
    const result = layout(method.return);
    if (result.includes('h')) layouts.set(key, result);
  }
}
/** The method that stops an object's work, if its type has one. */
function stopMethod(type: string): string | undefined {
  return [`${type}.shutdown`, `${type}.cancel`].find(key => {
    const method = methods.get(key);
    return method && method.return === '()' && !method.args.length;
  });
}
/** Describe a type for HandleReader in bridge.cc, which documents the grammar. */
function layout(type: string): string {
  if (type === '()') return '()';
  if (type === 'bool') return '1';
  if (scalarSizes[type]) return String(scalarSizes[type]);
  if (type === 'String' || type === 'Vec<u8>') return 'b';
  if (type === 'HashMap<String,String>') return '*(bb)';
  if (type.startsWith('Option<')) return '?' + layout(type.slice(7, -1));
  if (type.startsWith('Vec<')) return '*' + layout(type.slice(4, -1));
  const spec = schema.types[type];
  if (spec.kind === 'object') return `h${stopMethod(type) ?? ''};`;
  const group = (fields: Field[]) => `(${fields.map(f => layout(f.type)).join('')})`;
  return spec.variants ? `<${spec.variants.map(v => group(v.fields)).join('')}>` : group(spec.fields!);
}
interface ObjectState { type: string; handle: bigint; active: number; closed: boolean; released?: Promise<void>; finish?: () => void; pending?: Promise<void> }
const objects = new WeakMap<NativeObject, ObjectState>();
function warn(error: unknown): void { process.emitWarning(error instanceof Error ? error : String(error)); }
async function releaseHandle(handle: bigint): Promise<void> {
  const result = await bridge.release(handle);
  if (result.status) throw new InternalError(`SDK release failed (${result.status}): ${result.data.toString('utf8')}`);
}
// Async conversion also catches synchronous bridge errors, which would otherwise be uncaught here.
const finalizers = new FinalizationRegistry<bigint>(handle => { releaseHandle(handle).catch(warn); });
function state(value: NativeObject): ObjectState {
  const result = objects.get(value);
  if (!result) throw new TypeError('Expected a native SDK object');
  return result;
}
function release(s: ObjectState): Promise<void> {
  return s.released ??= releaseHandle(s.handle);
}
export abstract class NativeObject {
  protected constructor() { throw new TypeError('Use a native SDK factory method'); }
  /** Release after pending calls finish. Call shutdown first for deterministic owner shutdown. */
  dispose(): Promise<void> {
    const s = state(this);
    if (!s.closed) { s.closed = true; finalizers.unregister(this); }
    if (!s.active) return release(s);
    // Node 18 and 20 lack Promise.withResolvers.
    return s.pending ??= new Promise<void>(resolve => { s.finish = resolve; }).then(() => release(s));
  }
}
export interface NativeObject extends AsyncDisposable {
  /** Shut down or cancel the object if its type supports that, then dispose it.
   * This method exists only when the runtime provides Symbol.asyncDispose. */
  [Symbol.asyncDispose](): Promise<void>;
}
// Early Node 18 releases lack the symbol.
if (Symbol.asyncDispose) {
  Object.defineProperty(NativeObject.prototype, Symbol.asyncDispose, {
    configurable: true,
    writable: true,
    async value(this: NativeObject): Promise<void> {
      const s = state(this);
      const stop = stopMethod(s.type);
      try { if (stop && !s.closed) await invoke(stop, [this]); }
      finally { await this.dispose(); }
    },
  });
}
function object(name: string, handle: bigint): NativeObject {
  if (!handle) throw new InternalError('Null SDK handle');
  // This prototype belongs to a generated NativeObject subclass.
  const result = Object.create(constructors.get(name)!.prototype!) as NativeObject;
  objects.set(result, { type: name, handle, active: 0, closed: false });
  finalizers.register(result, handle, result);
  return result;
}
const scalarSizes: Record<string, number> = { u8: 1, i8: 1, u16: 2, i16: 2, u32: 4, i32: 4, u64: 8, i64: 8, f32: 4, f64: 8 };
const scalarWrites: Record<string, (buffer: Buffer, value: number) => number> = {
  u8: (b, v) => b.writeUInt8(v), i8: (b, v) => b.writeInt8(v),
  u16: (b, v) => b.writeUInt16LE(v), i16: (b, v) => b.writeInt16LE(v),
  u32: (b, v) => b.writeUInt32LE(v), i32: (b, v) => b.writeInt32LE(v),
  f32: (b, v) => b.writeFloatLE(v), f64: (b, v) => b.writeDoubleLE(v),
};
const scalarReads: Record<string, (buffer: Buffer) => number> = {
  u8: b => b.readUInt8(), i8: b => b.readInt8(), u16: b => b.readUInt16LE(), i16: b => b.readInt16LE(),
  u32: b => b.readUInt32LE(), i32: b => b.readInt32LE(), f32: b => b.readFloatLE(), f64: b => b.readDoubleLE(),
};
class Writer {
  private parts: Buffer[] = [];
  private size = 0;
  readonly owners = new Set<NativeObject>();
  private append(part: Buffer): void { this.parts.push(part); this.size += part.length; }
  private scalar(type: string, value: unknown): void {
    const part = Buffer.allocUnsafe(scalarSizes[type]);
    if (type === 'u64' || type === 'i64') {
      if (typeof value !== 'bigint') throw new TypeError(`Expected ${type} bigint`);
      if (type === 'u64') part.writeBigUInt64LE(value);
      else part.writeBigInt64LE(value);
    } else {
      if (typeof value !== 'number') throw new TypeError(`Expected ${type}`);
      if (type[0] !== 'f' && !Number.isInteger(value)) throw new TypeError(`Expected integer ${type}`);
      scalarWrites[type](part, value);
    }
    this.append(part);
  }
  private blob(bytes: Uint8Array): void {
    this.scalar('u32', bytes.byteLength);
    this.append(Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength));
  }
  write(name: string, value: unknown): void {
    if (scalarSizes[name]) return this.scalar(name, value);
    if (name === 'bool') {
      if (typeof value !== 'boolean') throw new TypeError('Expected boolean');
      return this.scalar('u8', value ? 1 : 0);
    }
    if (name === 'String') {
      if (typeof value !== 'string') throw new TypeError('Expected string');
      return this.blob(Buffer.from(value, 'utf8'));
    }
    if (name === 'Vec<u8>') {
      if (!(value instanceof Uint8Array)) throw new TypeError('Expected Uint8Array');
      return this.blob(value);
    }
    if (name.startsWith('Option<')) {
      this.write('bool', value !== null);
      if (value !== null) this.write(name.slice(7, -1), value);
      return;
    }
    if (name.startsWith('Vec<')) {
      if (!Array.isArray(value)) throw new TypeError('Expected array');
      this.scalar('u32', value.length);
      for (const item of value) this.write(name.slice(4, -1), item);
      return;
    }
    if (name === 'HashMap<String,String>') {
      const entries = Object.entries(record(value));
      this.scalar('u32', entries.length);
      for (const [key, item] of entries) { this.write('String', key); this.write('String', item); }
      return;
    }
    const spec = schema.types[name];
    if (spec.kind === 'object') {
      if (!(value instanceof NativeObject) || !constructors.get(name)!.prototype!.isPrototypeOf(value)) throw new TypeError(`Expected ${name}`);
      const s = state(value);
      if (s.closed) throw new InternalError(`${name} is disposed`);
      this.owners.add(value);
      return this.scalar('u64', s.handle);
    }
    let fields = spec.fields;
    const values = record(value);
    if (spec.variants) {
      const index = spec.variants.findIndex(v => v.name === values.tag);
      if (index < 0) throw new TypeError(`Invalid ${name} variant`);
      this.scalar('u32', index);
      fields = spec.variants[index].fields;
    }
    for (const f of fields!) {
      const v = values[f.name] === undefined && 'default' in f ? defaultValue(f) : values[f.name];
      this.write(f.type, v);
    }
  }
  bytes(): Buffer { return Buffer.concat(this.parts, this.size); }
}
function defaultValue(f: Field): unknown {
  return (f.type === 'u64' || f.type === 'i64') && typeof f.default === 'number' ? BigInt(f.default) : f.default;
}
class Reader {
  private pos = 0;
  readonly owned: NativeObject[] = [];
  constructor(private data: Buffer) {}
  private take(size: number): Buffer {
    if (!Number.isSafeInteger(size) || size < 0 || size > this.data.length - this.pos) throw new InternalError('Truncated SDK buffer');
    const start = this.pos;
    this.pos += size;
    return this.data.subarray(start, this.pos);
  }
  private scalar(type: string): number { return scalarReads[type](this.take(scalarSizes[type])); }
  private tag(): boolean {
    const value = this.scalar('u8');
    if (value > 1) throw new InternalError('Invalid SDK boolean');
    return !!value;
  }
  read(name: string): unknown {
    if (name === '()') return undefined;
    if (name === 'u64') return this.take(8).readBigUInt64LE();
    if (name === 'i64') return this.take(8).readBigInt64LE();
    if (scalarSizes[name]) return this.scalar(name);
    if (name === 'bool') return this.tag();
    if (name === 'String' || name === 'Vec<u8>') {
      const part = this.take(this.scalar('u32'));
      return name === 'String' ? new TextDecoder('utf-8', { fatal: true }).decode(part) : Buffer.from(part);
    }
    if (name.startsWith('Option<')) return this.tag() ? this.read(name.slice(7, -1)) : null;
    if (name.startsWith('Vec<')) {
      const length = this.scalar('u32');
      const result: unknown[] = [];
      for (let i = 0; i < length; i++) result.push(this.read(name.slice(4, -1)));
      return result;
    }
    if (name === 'HashMap<String,String>') {
      const result: Record<string, string> = Object.create(null);
      const length = this.scalar('u32');
      for (let i = 0; i < length; i++) {
        const key = this.read('String');
        const value = this.read('String');
        if (typeof key !== 'string' || typeof value !== 'string') throw new InternalError('Invalid SDK string map');
        result[key] = value;
      }
      return result;
    }
    const spec = schema.types[name];
    const entry = constructors.get(name)!;
    if (spec.kind === 'object') {
      const result = object(name, this.take(8).readBigUInt64LE());
      this.owned.push(result);
      return result;
    }
    let fields = spec.fields;
    let variant: string | undefined;
    if (spec.variants) {
      const item = spec.variants[this.scalar('u32')];
      if (!item) throw new InternalError(`Invalid ${name} tag`);
      variant = item.name;
      fields = item.fields;
    }
    const values: Record<string, unknown> = {};
    for (const f of fields!) values[f.name] = this.read(f.type);
    if (variant) values.tag = variant;
    return spec.kind === 'enum' ? values : entry.construct!(values);
  }
  decode(name: string): unknown {
    try {
      const value = this.read(name);
      if (this.pos !== this.data.length) throw new InternalError('Unexpected bytes after SDK value');
      return value;
    } catch (error) {
      for (const value of this.owned) value.dispose().catch(warn);
      throw error;
    }
  }
}
// This separate scope matters: a session keeps its callback, which must not retain the encoded
// spawn arguments of invoke.
function eventCallback(listener: unknown): EventCallback | undefined {
  if (listener == null) return undefined;
  const { on_event: onEvent, on_overflow: onOverflow } = record(listener);
  if (typeof onEvent !== 'function' || (onOverflow !== undefined && typeof onOverflow !== 'function')) throw new TypeError('Expected EventListener');
  return (sequence, bytes, last, events, outputBytes) => {
    try {
      if (bytes) onEvent.call(listener, sequence, new Reader(bytes).decode('Event'));
      else if (onOverflow) onOverflow.call(listener, { first_sequence: sequence, last_sequence: last, events, output_bytes: outputBytes });
      else process.emitWarning(`An event listener fell behind. Events ${sequence} to ${last} were discarded, with ${outputBytes} output bytes.`, { type: 'EventOverflow', code: 'TERMINAL_ENGINE_EVENT_OVERFLOW' });
    } catch (error) { warn(error); }
  };
}
/** Resolve after listeners receive every event that the SDK has already emitted. */
export async function flushEvents(): Promise<void> { await bridge.flush(); }
export async function invoke(key: string, values: unknown[]): Promise<unknown> {
  const method = methods.get(key);
  if (!method) throw new InternalError(`Unknown SDK method ${key}`);
  const types = method.static ? method.args.map(a => a.type) : [method.owner!, ...method.args.map(a => a.type)];
  if (types.length !== values.length) throw new TypeError(`Wrong argument count for ${key}`);
  const writer = new Writer();
  let listener: unknown;
  types.forEach((type, i) => {
    if (type === 'Option<EventListener>') listener = values[i];
    else writer.write(type, values[i]);
  });
  const callback = eventCallback(listener);
  const data = writer.bytes();
  for (const owner of writer.owners) state(owner).active++;
  try {
    const result = await bridge.call(key, data, layouts.get(key), callback);
    if (result.status === 0) return new Reader(result.data).decode(method.return);
    if (result.status === 1 && method.error) throw new Reader(result.data).decode(method.error);
    throw new InternalError(`${key} failed (${result.status}): ${result.data.toString('utf8')}`);
  } finally {
    for (const owner of writer.owners) {
      const s = state(owner);
      if (--s.active === 0) s.finish?.();
    }
  }
}
