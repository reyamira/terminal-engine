// Install one packed @terminal-engine/node archive in a temporary project and test it as a consumer.
// REMOTE_FIXTURE and DEVICE_BIN add remote and device contracts; see ../run-language-proof.sh.
import { spawnSync } from 'node:child_process';
import { copyFileSync, cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const paths = process.argv.slice(2).map(path => resolve(path));
if (paths.length !== 3) throw new Error('Usage: node check-package.mjs ARCHIVE SCHEMA_JSON NODE_MODULES_WITH_TYPESCRIPT');
const [archive, schema, tools] = paths;
const node = process.execPath;
const client = mkdtempSync(join(tmpdir(), 'terminal-engine-node-'));
const installed = join(client, 'node_modules/@terminal-engine/node');
const environment = { ...process.env, TERMINAL_ENGINE_NODE_PACKAGE: installed,
  TERMINAL_ENGINE_CONFORMANCE_FIXTURE: join(here, '../conformance/local-pty.tsv') };
for (const name of ['NODE_PATH', 'NODE_OPTIONS', 'LD_LIBRARY_PATH', 'LD_PRELOAD', 'TERMINAL_ENGINE_LIBRARY', 'TERMINAL_ENGINE_SDK_PREFIX']) {
  delete environment[name];
}

/** Run a command in the client project and return its output. */
function run(command, args, status = 0) {
  const result = spawnSync(command, args, { cwd: client, env: environment, encoding: 'utf8', timeout: 120000 });
  if (result.error) throw result.error;
  if (result.status !== status) {
    throw new Error(`${command} ${args.join(' ')} exited with ${result.status}, not ${status}\n${result.stdout}${result.stderr}`);
  }
  return result.stdout;
}
function expectOutput(output, text) {
  if (!output.includes(text)) throw new Error(`Expected ${JSON.stringify(text)} in ${JSON.stringify(output)}`);
}

try {
  writeFileSync(join(client, 'package.json'), '{"private":true}\n');
  run('npm', ['install', '--offline', '--ignore-scripts', '--no-audit', '--no-fund', '--package-lock=false', archive]);

  // Both module systems load the package.
  run(node, ['-e', `
    const te = require('@terminal-engine/node');
    te.native_build_info().then(info => {
      const { version } = require('@terminal-engine/node/package.json');
      require('node:assert/strict').equal(JSON.parse(info).engine_version, version);
    });
  `]);
  run(node, ['--input-type=module', '-e',
    'import { Session } from "@terminal-engine/node"; if (typeof Session.spawn_with_options !== "function") throw new Error("ESM import failed");']);

  // The command returns the output and the exit code of its program.
  const cli = join(client, 'node_modules/.bin/terminal-engine-node');
  run(cli, ['local']);
  expectOutput(run(cli, ['run', '/bin/sh', '-c', 'printf packaged-command']), 'packaged-command');
  expectOutput(run(cli, ['run', '/bin/sh', '-c', 'printf failed-command; exit 7'], 7), 'failed-command');

  for (const name of ['applications.cjs', 'consumer.cjs', 'conformance.cjs', 'consumer.ts']) {
    copyFileSync(join(here, 'tests', name), join(client, name));
  }
  copyFileSync(join(here, 'proof.ts'), join(client, 'proof.ts'));
  for (const name of ['applications.cjs', 'consumer.cjs', 'conformance.cjs']) process.stdout.write(run(node, [name]));

  const tsc = [join(tools, 'typescript/bin/tsc'), '--strict', '--skipLibCheck', '--target', 'es2022', '--typeRoots', join(tools, '@types')];
  run(node, [...tsc, '--noEmit', '--module', 'node16', '--moduleResolution', 'node16', 'consumer.ts']);
  run(node, [...tsc, '--module', 'commonjs', '--moduleResolution', 'node', '--esModuleInterop', 'proof.ts']);
  process.stdout.write(run(node, ['proof.js', 'local', schema]));
  if (process.env.REMOTE_FIXTURE) process.stdout.write(run(process.env.REMOTE_FIXTURE, [node, 'proof.js', 'remote']));
  if (process.env.DEVICE_BIN) {
    process.stdout.write(run(process.env.PYTHON || 'python3', [join(here, '../device-fixture.py'), node, 'proof.js', 'device']));
  }

  // JavaScript of another version rejects this library.
  const mismatch = join(client, 'mismatched');
  cpSync(installed, mismatch, { recursive: true });
  const manifest = JSON.parse(readFileSync(join(mismatch, 'package.json'), 'utf8'));
  writeFileSync(join(mismatch, 'package.json'), JSON.stringify({ ...manifest, version: '0.0.0' }));
  run(node, ['-e', "require('node:assert/strict').throws(() => require('./mismatched'), /does not match/)"]);
  console.log(`Installed Node package passed: ${archive}`);
} finally {
  rmSync(client, { recursive: true, force: true });
}
