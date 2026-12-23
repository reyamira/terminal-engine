import { existsSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';

interface Manifest { version: string; optionalDependencies?: Record<string, string> }
interface BuildRecord { version: string; target: { os: string; architecture: string } }
const root = dirname(__dirname);
const architectures: Record<string, string> = { x64: 'x86_64', arm64: 'aarch64' };

function json(path: string): unknown { return JSON.parse(readFileSync(path, 'utf8')); }
function hostTarget(): string {
  if (process.platform !== 'linux') return `${process.platform}-${process.arch}`;
  const { header } = process.report.getReport() as { header: { glibcVersionRuntime?: string } };
  return `linux-${process.arch}-${header.glibcVersionRuntime ? 'gnu' : 'musl'}`;
}
/** The npm platform name of this process, for example linux-x64-gnu. */
export const target = hostTarget();
/** Find the package that has the native files: this one if it is self-contained, else the platform package. */
function nativePackage(manifest: Manifest): string {
  if (existsSync(join(root, 'native', 'bridge.node'))) return root;
  const name = `@terminal-engine/node-${target}`;
  if (!manifest.optionalDependencies?.[name]) throw new Error(`Unsupported terminal-engine platform: ${target}`);
  try { return dirname(require.resolve(`${name}/package.json`)); }
  catch (cause) {
    throw new Error(`Cannot find the terminal-engine native package ${name}. Install optional dependencies for this platform.`, { cause });
  }
}
/** Load the native bridge of this exact package version. The bridge loads the shared C library. */
export function loadBridge(): unknown {
  const manifest = json(join(root, 'package.json')) as Manifest;
  const native = nativePackage(manifest);
  const { version, target: { os, architecture } } = json(join(native, 'BUILD.json')) as BuildRecord;
  if (version !== manifest.version || os !== process.platform || architecture !== architectures[process.arch]) {
    throw new Error(`Native terminal-engine library ${version} for ${os} ${architecture} does not match ` +
      `@terminal-engine/node ${manifest.version} on ${target}. Reinstall matching packages.`);
  }
  return require(join(native, 'native', 'bridge.node'));
}
