import { mkdtemp, rm, readdir, readFile, copyFile, cp, writeFile } from 'node:fs/promises';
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
const environment = { ...process.env };
for (const variable of ['NODE_PATH', 'NODE_OPTIONS', 'LD_LIBRARY_PATH', 'LD_PRELOAD',
  'DYLD_LIBRARY_PATH', 'DYLD_FALLBACK_LIBRARY_PATH', 'DYLD_INSERT_LIBRARIES']) {
  delete environment[variable];
}
function run(command, args, extra = {}) {
  const result = spawnSync(command, args, { cwd: temporary, stdio: 'inherit', env: environment, timeout: 30000, ...extra });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(command + ' failed: ' + result.status);
}
try {
  run('npm', ['install', '--ignore-scripts', '--offline', '--omit=optional', '--no-audit', '--no-fund',
    '--prefix', temporary, ...tarballs.map(name => join(here, 'dist', name))]);
  const packagePath = join(temporary, 'node_modules/@terminal-engine/node');
  const env = { ...environment, TERMINAL_ENGINE_NODE_PACKAGE: packagePath };
  run(process.execPath, ['-e', `
    const assert = require('node:assert/strict');
    const metadata = require(${JSON.stringify(join(packagePath, 'package.json'))});
    const expectedVersion = ${JSON.stringify(version)};
    assert.equal(metadata.version, expectedVersion);
    for (const dependency of Object.values(metadata.optionalDependencies)) {
      assert.equal(dependency, expectedVersion);
    }
    const nativePackage = '@terminal-engine/node-' + ${JSON.stringify(target)};
    assert.equal(require(nativePackage + '/package.json').version, expectedVersion);
    assert.equal(JSON.parse(require(nativePackage).nativeBuildInfo()).engine_version, expectedVersion);
  `]);
  run(join(temporary, 'node_modules/.bin/terminal-engine-node'), ['local']);
  run(process.execPath, [join(packagePath, 'example.cjs'), 'run', '/bin/sh', '-c', 'printf packaged-command']);
  const exited = spawnSync(process.execPath,
    [join(packagePath, 'example.cjs'), 'run', '/bin/sh', '-c', 'printf failed-command; exit 7'],
    { cwd: temporary, env: environment, encoding: 'utf8', timeout: 10000 });
  if (exited.error) throw exited.error;
  if (exited.status !== 7 || !exited.stdout.includes('failed-command')) {
    throw new Error('Packaged CLI lost the child exit code or final screen');
  }
  run(process.execPath, [join(here, 'tests/applications.cjs')], { env });
  run(process.execPath, [join(here, 'tests/consumer.cjs')], { env });
  run(process.execPath, [join(here, 'tests/conformance.cjs')], { env });
  run(process.execPath, ['--input-type=module', '-e',
    'import { Session } from ' + JSON.stringify(join(packagePath, 'index.cjs')) + '; if (typeof Session.spawn !== "function") throw new Error("ESM import failed");']);
  await copyFile(join(here, 'tests/consumer.ts'), join(temporary, 'consumer.ts'));
  run('tsc', ['--noEmit', '--strict', '--target', 'es2022', '--module', 'node16',
    '--moduleResolution', 'node16', join(temporary, 'consumer.ts')]);
  const mismatch = join(temporary, 'mismatched-native');
  await cp(packagePath, mismatch, { recursive: true });
  await copyFile(join(temporary, 'node_modules/@terminal-engine/node-' + target, 'terminal-engine.node'),
    join(mismatch, 'terminal-engine.' + target + '.node'));
  const metadata = JSON.parse(await readFile(join(mismatch, 'package.json'), 'utf8'));
  metadata.version = '0.0.0';
  await writeFile(join(mismatch, 'package.json'), JSON.stringify(metadata));
  run(process.execPath, ['-e', `
    const assert = require('node:assert/strict');
    assert.throws(() => require(${JSON.stringify(mismatch)}), /Native terminal-engine library does not match/);
  `]);
  console.log('Packaged CJS, ESM, TypeScript, PTY, cancellation, lifecycle and conformance consumers passed.');
} finally {
  await rm(temporary, { recursive: true, force: true });
}
