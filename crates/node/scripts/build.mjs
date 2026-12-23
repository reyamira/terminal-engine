import { readFile, mkdir, copyFile, writeFile, readdir, cp, rm } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { dirname, resolve, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';
import { stageRustLicenses } from './licenses.mjs';

const here = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const root = resolve(here, '../..');
const args = process.argv.slice(2);
let reuse = false;
let requestedTarget;
for (let index = 0; index < args.length; index++) {
  const arg = args[index];
  if (arg === '--reuse' && !reuse) reuse = true;
  else if (arg === '--target' && !requestedTarget && args[index + 1] && !args[index + 1].startsWith('--')) {
    requestedTarget = args[++index];
  } else throw new Error('Usage: node scripts/build.mjs [--reuse] [--target RUST_TARGET]');
}
function run(command, arguments_, cwd = root) {
  const result = spawnSync(command, arguments_, { cwd, stdio: 'inherit', env });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(command + ' failed: ' + result.status);
}
const triples = {
  'x86_64-unknown-linux-gnu': 'linux-x64-gnu',
  'aarch64-unknown-linux-gnu': 'linux-arm64-gnu',
  'x86_64-unknown-linux-musl': 'linux-x64-musl',
  'aarch64-unknown-linux-musl': 'linux-arm64-musl',
  'x86_64-apple-darwin': 'darwin-x64',
  'aarch64-apple-darwin': 'darwin-arm64',
};
let triple = requestedTarget ?? process.env.CARGO_BUILD_TARGET;
if (!triple) {
  const result = spawnSync('rustc', ['-vV'], { encoding: 'utf8' });
  if (result.status !== 0) throw new Error(result.stderr || 'rustc failed');
  triple = /^host: (.+)$/m.exec(result.stdout)?.[1];
}
const target = triples[triple];
if (!target) throw new Error('Unsupported Rust target: ' + triple);
const targetDir = process.env.CARGO_TARGET_DIR ? resolve(process.env.CARGO_TARGET_DIR) : join(root, 'target/graphics');
const env = {
  ...process.env,
  CARGO_TARGET_DIR: targetDir,
  TE_BUILD_TARGET: triple,
  GHOSTTY_SOURCE_ARCHIVE: process.env.GHOSTTY_SOURCE_ARCHIVE ?? join(root, 'target/sources/ghostty.tar.gz'),
  GHOSTTY_ZIG_SYSTEM_DIR: process.env.GHOSTTY_ZIG_SYSTEM_DIR ?? join(root, 'target/sources/deps'),
};
const baseline = process.env.TERMINAL_ENGINE_GLIBC;
if (baseline && (!target.endsWith('-gnu') || !/^2\.\d+$/.test(baseline))) {
  throw new Error('TERMINAL_ENGINE_GLIBC requires a GNU Linux target and a 2.MINOR version');
}
if (!reuse) run('bash', [join(root, 'scripts/native-build-env.sh'), '--cargo', root,
  'cargo', baseline ? 'zigbuild' : 'build', '--manifest-path', join(here, 'Cargo.toml'),
  '--release', '--locked', '--target', baseline ? `${triple}.${baseline}` : triple]);
const artifact = join(targetDir, triple, 'release',
  triple.includes('apple') ? 'libterminal_engine_node.dylib' : 'libterminal_engine_node.so');
const pkg = JSON.parse(await readFile(join(here, 'package.json'), 'utf8'));
const nativeDir = join(here, 'dist', target);
await rm(nativeDir, { recursive: true, force: true });
await mkdir(nativeDir, { recursive: true });
await copyFile(artifact, join(nativeDir, 'terminal-engine.node'));
await copyFile(artifact, join(here, 'terminal-engine.' + target + '.node'));
const hostTarget = [process.platform, process.arch, process.platform === 'linux'
  ? (process.report.getReport().header.glibcVersionRuntime ? 'gnu' : 'musl') : undefined].filter(Boolean).join('-');
if (target === hostTarget) {
  const native = createRequire(import.meta.url)(join(here, 'terminal-engine.' + target + '.node'));
  const info = typeof native.nativeBuildInfo === 'function' ? JSON.parse(native.nativeBuildInfo()) : null;
  if (info?.engine_version !== pkg.version || JSON.stringify(info.features) !== JSON.stringify(['local'])) {
    throw new Error('Native build version or features do not match the Node package; build without --reuse');
  }
}
for (const license of ['LICENSE-APACHE', 'LICENSE-MIT']) {
  await copyFile(join(root, license), join(here, license));
  await copyFile(join(root, license), join(nativeDir, license));
}
const licenses = join(nativeDir, 'licenses');
await mkdir(licenses, { recursive: true });
await stageRustLicenses(join(here, 'Cargo.toml'), triple, licenses);
for (const file of await readdir(join(root, 'resources/ghostty'))) {
  if (file.startsWith('NOTICE') && file.endsWith('.txt')) {
    await copyFile(join(root, 'resources/ghostty', file), join(licenses, file));
  }
}
await cp(join(root, 'resources/ghostty/licenses'), join(licenses, 'ghostty'), { recursive: true });
await cp(join(root, 'crates/native/libghostty-vt-sys/licenses'), join(licenses, 'native'), { recursive: true });
const compiler = spawnSync('rustc', ['--version'], { encoding: 'utf8' });
if (compiler.status !== 0) throw new Error(compiler.stderr || 'rustc failed');
function inspect(command, arguments_) {
  const result = spawnSync(command, arguments_, { encoding: 'utf8' });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(result.stderr || command + ' failed');
  return result.stdout;
}
let linkage;
if (target.startsWith('linux-')) {
  const dynamic = inspect('readelf', ['-dW', artifact]);
  if (/RPATH|RUNPATH/.test(dynamic)) throw new Error('Native package must not use a runtime library search path');
  const versions = [...new Set(inspect('readelf', ['-VW', artifact]).match(/GLIBC_[0-9.]+/g))];
  versions.sort((left, right) => {
    const a = left.slice(6).split('.').map(Number);
    const b = right.slice(6).split('.').map(Number);
    for (let i = 0; i < Math.max(a.length, b.length); i++) {
      const difference = (a[i] ?? 0) - (b[i] ?? 0);
      if (difference) return difference;
    }
    return 0;
  });
  linkage = {
    needed: [...dynamic.matchAll(/\(NEEDED\).*\[([^\]]+)\]/g)].map(match => match[1]),
    ...(versions.length ? { minimumGlibc: versions.at(-1).slice(6) } : {}),
  };
  if (baseline && (!linkage.minimumGlibc ||
      linkage.minimumGlibc.localeCompare(baseline, 'en', { numeric: true }) > 0)) {
    throw new Error(`Native addon requires glibc ${linkage.minimumGlibc}; expected at most ${baseline}`);
  }
} else {
  linkage = { libraries: inspect('otool', ['-L', artifact]), loadCommands: inspect('otool', ['-l', artifact]) };
}
await writeFile(join(nativeDir, 'PLATFORM.json'), JSON.stringify({
  rustTarget: triple, nodeApi: 6, rustc: compiler.stdout.trim(), linkage,
}, null, 2) + '\n');
const [os, cpu, libc] = target.split('-');
await writeFile(join(nativeDir, 'package.json'), JSON.stringify({
  name: '@terminal-engine/node-' + target, version: pkg.version,
  description: 'Native Node-API 6 terminal-engine binary for ' + target,
  license: pkg.license, main: 'terminal-engine.node',
  files: ['terminal-engine.node', 'LICENSE-*', 'licenses', 'PLATFORM.json'], os: [os], cpu: [cpu],
  ...(libc ? { libc: [libc === 'gnu' ? 'glibc' : libc] } : {}),
  engines: pkg.engines,
}, null, 2) + '\n');
run('npm', ['pack', '--ignore-scripts', '--pack-destination', join(here, 'dist')], nativeDir);
run('npm', ['pack', '--ignore-scripts', '--pack-destination', join(here, 'dist')], here);
console.log('Release packages: ' + join(here, 'dist') + ' (' + triple + ')');
