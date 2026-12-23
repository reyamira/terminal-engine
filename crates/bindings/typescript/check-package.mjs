import { mkdtemp, rm, readdir, readFile, copyFile, cp, writeFile, mkdir, symlink, realpath } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';

const here = dirname(fileURLToPath(import.meta.url));
const [output, ...options] = process.argv.slice(2);
if (!output || options.length % 2) throw new Error('Usage: node check-package.mjs OUT [--node PATH] [--tsc PATH]');
const settings = new Map();
for (let index = 0; index < options.length; index += 2) {
  if (!['--node', '--tsc'].includes(options[index])) throw new Error('Unknown option: ' + options[index]);
  settings.set(options[index], resolve(options[index + 1]));
}
const root = resolve(output);
const node = settings.get('--node') || process.execPath;
const tsc = await realpath(settings.get('--tsc') || join(root, 'package/node_modules/.bin/tsc'));
const metadata = JSON.parse(await readFile(join(root, 'package/package.json'), 'utf8'));
const version = metadata.version;
const temporary = await mkdtemp(join(tmpdir(), 'terminal-engine-node-'));
const environment = { ...process.env };
for (const variable of ['NODE_PATH', 'NODE_OPTIONS', 'LD_LIBRARY_PATH', 'LD_PRELOAD',
  'DYLD_LIBRARY_PATH', 'DYLD_FALLBACK_LIBRARY_PATH', 'DYLD_INSERT_LIBRARIES',
  'TERMINAL_ENGINE_LIBRARY', 'TERMINAL_ENGINE_SDK_PREFIX', 'TERMINAL_ENGINE_NODE_PACKAGE']) {
  delete environment[variable];
}
function executable(name) {
  const result = spawnSync('/bin/sh', ['-c', 'command -v "$1"', 'sh', name], { encoding: 'utf8' });
  if (result.error) throw result.error;
  if (result.status !== 0) return null;
  return result.stdout.trim();
}
function run(command, args, extra = {}) {
  const result = spawnSync(command, args, { cwd: temporary, env: environment, encoding: 'utf8', timeout: 30000, ...extra });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(command + ' failed: ' + result.status + '\n' + result.stdout + result.stderr);
  return result.stdout;
}
try {
  const runtime = join(temporary, 'runtime');
  await mkdir(runtime);
  await symlink(node, join(runtime, 'node'));
  const npm = executable('npm');
  if (!npm) throw new Error('npm is required');
  for (const tool of ['npm', 'sh', 'stty', 'dd', 'vim']) {
    const path = executable(tool);
    if (path) await symlink(path, join(runtime, tool));
  }
  environment.PATH = runtime;
  const identity = JSON.parse(run(node, ['-e', `
    if (Number(process.versions.node.split('.')[0]) < 18) throw new Error('Node 18 or newer is required');
    console.log(JSON.stringify({ version: process.version, target: [process.platform, process.arch,
      process.platform === 'linux' ? (process.report.getReport().header.glibcVersionRuntime ? 'gnu' : 'musl') : undefined
    ].filter(Boolean).join('-') }));
  `]));
  const target = identity.target;
  const nativeName = '@terminal-engine/node-' + target;
  const bundled = (await readdir(join(root, 'bundled'))).filter(name => name.endsWith('.tgz'));
  if (bundled.length !== 1) throw new Error('Expected exactly one bundled host archive');
  const cases = [
    ['bundled', [join(root, 'bundled', bundled[0])]],
    ['npm', [join(root, 'npm', 'terminal-engine-node-' + version + '.tgz'),
      join(root, 'npm', 'terminal-engine-node-' + target + '-' + version + '.tgz')]],
  ];
  for (const [delivery, archives] of cases) {
    const client = join(temporary, delivery);
    await mkdir(client);
    await writeFile(join(client, 'package.json'), '{"private":true}\n');
    run(process.execPath, [await realpath(npm), 'install', '--ignore-scripts', '--offline', '--omit=optional',
      '--no-audit', '--no-fund', '--no-save', '--package-lock=false', '--prefix', client, ...archives]);
    const packagePath = join(client, 'node_modules/@terminal-engine/node');
    const env = { ...environment, TERMINAL_ENGINE_NODE_PACKAGE: packagePath,
      TERMINAL_ENGINE_CONFORMANCE_FIXTURE: join(client, 'local-pty.tsv') };
    await copyFile(join(here, '../conformance/local-pty.tsv'), env.TERMINAL_ENGINE_CONFORMANCE_FIXTURE);
    for (const name of ['applications.cjs', 'consumer.cjs', 'conformance.cjs', 'consumer.ts']) {
      await copyFile(join(here, 'tests', name), join(client, name));
    }
    run(node, ['-e', `
      const assert = require('node:assert/strict');
      const pkg = require('@terminal-engine/node/package.json');
      assert.equal(pkg.version, ${JSON.stringify(version)});
      ${delivery === 'npm' ? `assert.equal(Object.keys(pkg.optionalDependencies).length, 6);
      for (const value of Object.values(pkg.optionalDependencies)) assert.equal(value, pkg.version);`
        : 'assert.equal(Object.keys(pkg.optionalDependencies || {}).length, 0);'}
      const te = require('@terminal-engine/node');
      assert.equal(typeof te.Session.spawn_with_options, 'function');
      te.native_build_info().then(info => assert.equal(JSON.parse(info).engine_version, pkg.version))
        .catch(error => { console.error(error); process.exitCode = 1; });
      ${delivery === 'npm' ? `assert.equal(require(${JSON.stringify(nativeName + '/package.json')}).version, pkg.version);` : ''}
    `], { cwd: client });
    run(node, ['--input-type=module', '-e',
      'import { Session, SpawnOptions } from "@terminal-engine/node"; if (typeof Session.spawn_with_options !== "function" || typeof SpawnOptions !== "function") throw new Error("ESM import failed");'], { cwd: client });
    const cli = join(client, 'node_modules/.bin/terminal-engine-node');
    run(node, [cli, 'local'], { cwd: client });
    const success = run(node, [cli, 'run', '/bin/sh', '-c', 'printf packaged-command'], { cwd: client });
    if (!success.includes('packaged-command')) throw new Error('Packaged CLI lost final output');
    const exited = spawnSync(node, [cli, 'run', '/bin/sh', '-c', 'printf failed-command; exit 7'],
      { cwd: client, env: environment, encoding: 'utf8', timeout: 10000 });
    if (exited.error) throw exited.error;
    if (exited.status !== 7 || !exited.stdout.includes('failed-command')) {
      throw new Error('Packaged CLI lost the child exit code or final screen: ' + exited.stderr);
    }
    for (const name of ['applications.cjs', 'consumer.cjs', 'conformance.cjs']) {
      process.stdout.write(run(node, [join(client, name)], { cwd: client, env }));
    }
    run(node, [tsc, '--noEmit', '--strict', '--skipLibCheck', '--target', 'es2022', '--module', 'node16',
      '--moduleResolution', 'node16', '--typeRoots', join(root, 'package/node_modules/@types'), join(client, 'consumer.ts')], { cwd: client });
    const mismatch = join(client, 'mismatched-native');
    await cp(packagePath, mismatch, { recursive: true });
    const changed = { ...JSON.parse(await readFile(join(packagePath, 'package.json'), 'utf8')), version: '0.0.0' };
    await writeFile(join(mismatch, 'package.json'), JSON.stringify(changed));
    run(node, ['-e', `
      require('node:assert/strict').throws(() => require(${JSON.stringify(mismatch)}), /does not match/);
    `], { cwd: client });
    console.log(`${delivery}: installed CJS, ESM, TypeScript, CLI, PTY, cancellation and conformance passed on ${identity.version} (${node}).`);
  }
} finally {
  await rm(temporary, { recursive: true, force: true });
}
