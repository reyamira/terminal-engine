import { readFileSync, writeFileSync, mkdirSync } from 'node:fs';
import { resolve } from 'node:path';

const [schemaFile, output] = process.argv.slice(2);
if (!schemaFile || !output) throw new Error('Usage: node generate.mjs SCHEMA OUTPUT_SOURCE_DIRECTORY');
const schema = JSON.parse(readFileSync(schemaFile, 'utf8'));
const types = schema.types;
const type = name => {
  if (name === '()') return 'void';
  if (name === 'String') return 'string';
  if (name === 'bool') return 'boolean';
  if (name === 'u64' || name === 'i64') return 'bigint';
  if (/^[uif]\d+$/.test(name)) return 'number';
  if (name === 'Vec<u8>') return 'Uint8Array';
  if (name.startsWith('Vec<')) return `ReadonlyArray<${type(name.slice(4, -1))}>`;
  if (name.startsWith('Option<')) return `${type(name.slice(7, -1))} | null`;
  if (name === 'HashMap<String,String>') return 'Readonly<Record<string, string>>';
  if (name === 'EventListener') return 'EventListener';
  if (!types[name]) throw new Error(`Unsupported schema type ${name}`);
  return name;
};
const q = JSON.stringify;
const fieldsType = fields => fields.map(f => `${q(f.name)}: ${type(f.type)}`).join('; ');
const initial = f => {
  if (f.default === null) return 'null';
  if ((f.type === 'u64' || f.type === 'i64') && typeof f.default === 'number') return `${f.default}n`;
  return JSON.stringify(f.default);
};
const lines = [
  '// Generated from the installed native SDK schema. Do not edit.',
  'import { NativeObject, invoke, register, configure, TypedError } from "./runtime";',
  'import schema from "./schema";',
  '/** Events discarded because a listener fell behind. Sequences are inclusive. */',
  'export interface EventOverflow {',
  '  readonly first_sequence: bigint;',
  '  readonly last_sequence: bigint;',
  '  readonly events: bigint;',
  '  readonly output_bytes: bigint;',
  '}',
  '/** Receives queued events on the JavaScript thread, not the native owner thread.',
  ' * Do not block the event loop. Events own their data and can be retained.',
  ' * All events emitted before a native call returned arrive before its promise settles.',
  ' * After shutdown() resolves, no further event arrives. Raw output can contain secrets.',
  ' * Listener exceptions produce process warnings, not native failures.',
  ' * The SDK keeps the listener until the session ends. If it refers to its Session, call shutdown.',
  ' * A listener alone does not keep Node running. */',
  'export interface EventListener {',
  '  on_event(sequence: bigint, event: Event): void;',
  '  /** Each session queues at most 4,096 events or 8 MiB. Then it discards output and resize events',
  '   * until this call reports the loss in stream order. It never discards Exit or Drained.',
  '   * The terminal state stays complete: use observe() to recover. Without this method, each loss',
  '   * produces a process warning with code TERMINAL_ENGINE_EVENT_OVERFLOW. */',
  '  on_overflow?(overflow: EventOverflow): void;',
  '}',
];
function method(m) {
  const params = m.args.map(a => `$${a.name}: ${type(a.type)}`).join(', ');
  const key = (m.owner ? m.owner + '.' : '') + m.name;
  const args = m.args.map(a => '$' + a.name).join(', ');
  const values = !m.static ? `this${args ? ', ' + args : ''}` : args;
  return `${m.owner ? (m.static ? 'static ' : '') : 'export function '}${m.name}(${params}): Promise<${type(m.return)}> { return invoke(${q(key)}, [${values}]) as Promise<${type(m.return)}>; }`;
}
for (const [name, spec] of Object.entries(types)) {
  if (spec.kind === 'object') {
    lines.push(`export class ${name} extends NativeObject {`);
    for (const m of schema.methods.filter(m => m.owner === name)) lines.push('  ' + method(m));
    lines.push('}');
  } else if (spec.kind === 'record') {
    lines.push(`export class ${name} {`);
    for (const f of spec.fields) lines.push(`  readonly ${q(f.name)}: ${type(f.type)};`);
    const input = spec.fields.map(f => `${q(f.name)}${'default' in f ? '?' : ''}: ${type(f.type)}`).join('; ');
    const optional = spec.fields.every(f => 'default' in f) ? ' = {}' : '';
    lines.push(`  constructor(fields: { ${input} }${optional}) {`);
    for (const f of spec.fields) {
      const value = 'default' in f ? `fields[${q(f.name)}] === undefined ? ${initial(f)} : fields[${q(f.name)}]!` : `fields[${q(f.name)}]`;
      lines.push(`    this[${q(f.name)}] = ${value};`);
    }
    lines.push('  }', '}');
  } else if (spec.kind === 'enum') {
    lines.push(`export type ${name} = ${spec.variants.map(v => `{ readonly tag: ${q(v.name)}; ${fieldsType(v.fields)} }`).join(' | ')};`);
    lines.push(`export const ${name} = {`);
    for (const v of spec.variants) {
      const result = `Extract<${name}, { tag: ${q(v.name)} }>`;
      lines.push(v.fields.length
        ? `  ${q(v.name)}: (fields: { ${fieldsType(v.fields)} }): ${result} => ({ ...fields, tag: ${q(v.name)} }),`
        : `  ${q(v.name)}: Object.freeze({ tag: ${q(v.name)} }) as ${result},`);
    }
    lines.push('};');
  } else if (spec.kind === 'error') {
    lines.push(`export type ${name}Value = ${spec.variants.map(v => `{ tag: ${q(v.name)}; ${fieldsType(v.fields)} }`).join(' | ')};`);
    lines.push(`export class ${name} extends TypedError {`);
    lines.push(`  declare readonly tag: ${name}Value["tag"];`);
    lines.push(`  constructor(readonly value: ${name}Value) { super(${q(name)}, value); }`);
    for (const v of spec.variants) {
      lines.push(`  static ${v.name}(${v.fields.length ? `fields: { ${fieldsType(v.fields)} }` : ''}): ${name} { return new ${name}({ ${v.fields.length ? '...fields, ' : ''}tag: ${q(v.name)} }); }`);
    }
    lines.push('}');
  } else throw new Error(`Unsupported SDK kind ${spec.kind}`);
  // Only fields decoded from this exact schema reach these constructors.
  lines.push(spec.kind === 'object'
    ? `register(${q(name)}, { prototype: ${name}.prototype });`
    : spec.kind === 'record' || spec.kind === 'error'
      ? `register(${q(name)}, { construct: fields => new ${name}(fields as ConstructorParameters<typeof ${name}>[0]) });`
      : `register(${q(name)}, {});`);
}
for (const m of schema.methods.filter(m => !m.owner)) lines.push(method(m));
lines.push('configure(schema);', 'export const sdkSchema = schema;');
mkdirSync(output, { recursive: true });
writeFileSync(resolve(output, 'api.ts'), lines.join('\n') + '\n');
writeFileSync(resolve(output, 'schema.ts'), `export default ${JSON.stringify(schema)};\n`);
