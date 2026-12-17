import { mkdtemp, rm, readdir, readFile, copyFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';

const here = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const version = JSON.parse(await readFile(join(here, 'package.json'), 'utf8')).version;
const target = [process.platform, process.arch, process.platform === 'linux'
  ? (process.report.getReport().header.glibcVersionRuntime ? 'gnu' : 'musl') : undefined].filter(Boolean).join('-');
const files = await readdir(join(here, 'dist'));
const tarballs = [
  'terminal-engine-node-' + version + '.tgz',
  'terminal-engine-node-' + target + '-' + version + '.tgz',
];
for (const name of tarballs) if (!files.includes(name)) throw new Error('Build the host packages first: missing ' + name);
const temporary = await mkdtemp(join(tmpdir(), 'terminal-engine-node-'));
function run(command, args, extra = {}) {
  const result = spawnSync(command, args, { cwd: temporary, stdio: 'inherit', ...extra });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(command + ' failed: ' + result.status);
}
try {
  run('npm', ['install', '--ignore-scripts', '--offline', '--omit=optional', '--no-audit', '--no-fund',
    '--prefix', temporary, ...tarballs.map(name => join(here, 'dist', name))]);
  const packagePath = join(temporary, 'node_modules/@terminal-engine/node');
  const env = { ...process.env, TERMINAL_ENGINE_NODE_PACKAGE: packagePath };
  run(process.execPath, [join(here, 'tests/consumer.cjs')], { env });
  run(process.execPath, [join(here, 'tests/conformance.cjs')], { env });
  run(process.execPath, ['--input-type=module', '-e',
    'import { Session } from ' + JSON.stringify(join(packagePath, 'index.cjs')) + '; if (typeof Session.spawn !== "function") throw new Error("ESM import failed");']);
  await copyFile(join(here, 'tests/consumer.ts'), join(temporary, 'consumer.ts'));
  run('tsc', ['--noEmit', '--strict', '--target', 'es2022', '--module', 'node16',
    '--moduleResolution', 'node16', join(temporary, 'consumer.ts')]);
  console.log('Packaged CJS, ESM, TypeScript, PTY, cancellation, lifecycle and conformance consumers passed.');
} finally {
  await rm(temporary, { recursive: true, force: true });
}
