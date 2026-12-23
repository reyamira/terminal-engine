// Compile native/bridge.node in the current directory for the target of TERMINAL_ENGINE_SDK_PREFIX.
// CXX_<rust_target>, TARGET_CXX (other targets) or CXX (this host) selects the compiler.
// Other targets and TERMINAL_ENGINE_GLIBC builds default to Zig, which has their system libraries.
import { spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { nativeTarget } from './native-target.mjs';

const prefix = process.env.TERMINAL_ENGINE_SDK_PREFIX;
if (!prefix) throw new Error('Set TERMINAL_ENGINE_SDK_PREFIX to the native SDK prefix');
const target = nativeTarget(prefix);
const baseline = process.env.TERMINAL_ENGINE_GLIBC;
if (baseline && target.libc !== 'gnu') throw new Error('TERMINAL_ENGINE_GLIBC requires a GNU Linux target');

function hostTarget() {
  const libc = process.platform !== 'linux' ? []
    : [process.report.getReport().header.glibcVersionRuntime ? 'gnu' : 'musl'];
  return [process.platform, process.arch, ...libc].join('-');
}
function compiler() {
  const host = hostTarget() === target.npm;
  const selected = process.env['CXX_' + target.triple.replaceAll('-', '_')]
    || (host ? !baseline && (process.env.CXX || 'c++') : process.env.TARGET_CXX);
  if (selected) return selected.trim().split(/\s+/);
  const system = target.os === 'darwin' ? `macos.${target.record.target.minimum_macos}`
    : target.libc === 'musl' ? 'linux-musl'
      : `linux-gnu.${baseline || target.record.target.minimum_glibc}`;
  return [process.env.ZIG || 'zig', 'c++', '-target', `${target.architecture}-${system}`];
}
const command = compiler();
const zig = command[1] === 'c++';
if (process.argv[2] === '--compiler') {
  // Print the identity of this compilation for the build cache.
  console.log(command.join(' '));
  const version = spawnSync(command[0], [zig ? 'version' : '--version'], { stdio: ['ignore', 'inherit', 'inherit'] });
  if (version.error) throw version.error;
  process.exit(version.status ?? 1);
}
const headers = [process.env.NODE_INCLUDE_DIR, resolve(dirname(process.execPath), '../include/node'),
  '/usr/include/node', '/usr/local/include/node'].find(path => path && existsSync(resolve(path, 'node_api.h')));
if (!headers) throw new Error('Node development headers are required; set NODE_INCLUDE_DIR');

const link = target.os === 'darwin'
  ? ['-undefined', 'dynamic_lookup', ...(zig ? ['-Wl,-s'] : ['-arch', target.cpu === 'x64' ? 'x86_64' : 'arm64',
    `-mmacosx-version-min=${target.record.target.minimum_macos}`])]
  // A host compiler links the system libstdc++, which Node.js itself needs. Zig links its own C++
  // runtime statically, and the export map keeps that copy apart from the one in the Node process.
  : ['-ldl', '-Wl,--strip-debug', '-Wl,--version-script=native/exports.map'];
const root = process.env.TE_NATIVE_BUILD_ROOT ?? fileURLToPath(new URL('../../..', import.meta.url));
const helper = process.env.TE_NATIVE_BUILD_ENV ?? resolve(root, 'scripts/native-build-env.sh');
const result = spawnSync('bash', [helper, '--cc', root, ...command,
  '-std=c++17', '-O2', '-fPIC', '-shared', '-pthread', '-fvisibility=hidden', '-DNAPI_VERSION=8',
  '-DNODE_GYP_MODULE_NAME=terminal_engine_bridge', '-I', headers, '-I', resolve(prefix, 'include'),
  'native/bridge.cc', '-o', 'native/bridge.node', ...link], { stdio: 'inherit' });
if (result.error) throw result.error;
process.exitCode = result.status ?? 1;
