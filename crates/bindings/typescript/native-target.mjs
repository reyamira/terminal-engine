import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

const targets = JSON.parse(readFileSync(new URL('targets.json', import.meta.url), 'utf8'));
const architectures = { x64: 'x86_64', arm64: 'aarch64' };
const json = path => JSON.parse(readFileSync(path, 'utf8'));

/** Every npm target, in the order of the published optional dependencies. */
export const npmTargets = Object.values(targets);

/** Identify the target of a native SDK prefix from its own records, not from this host. */
export function nativeTarget(prefix) {
  const record = json(resolve(prefix, 'BUILD.json'));
  const triple = json(resolve(prefix, 'notices/license-inventory.json')).target;
  const npm = targets[triple];
  if (!npm) throw new Error(`Unsupported Node.js target: ${triple}`);
  const [os, cpu, libc] = npm.split('-');
  if (record.target.os !== os || record.target.architecture !== architectures[cpu]
      || (os === 'linux' && (libc === 'gnu') !== Boolean(record.target.minimum_glibc))) {
    throw new Error(`BUILD.json does not describe a ${triple} library`);
  }
  const library = os === 'darwin' ? 'libterminal_engine_interop.dylib' : 'libterminal_engine_interop.so.1';
  return { triple, npm, os, cpu, libc, architecture: architectures[cpu], library, record };
}
