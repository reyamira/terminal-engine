import { existsSync, readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

if (process.platform !== 'linux' || process.arch !== 'x64') throw new Error('This SDK package requires Linux x64');
const prefix = process.env.TERMINAL_ENGINE_SDK_PREFIX;
if (!prefix) throw new Error('Set TERMINAL_ENGINE_SDK_PREFIX to the extracted native SDK');
const record = JSON.parse(readFileSync(resolve(prefix, 'BUILD.json'), 'utf8'));
if (record.target.os !== 'linux' || record.target.architecture !== 'x86_64' || !record.target.minimum_glibc)
  throw new Error('This npm package requires a Linux x86_64 glibc SDK');
const candidates = [process.env.NODE_INCLUDE_DIR, resolve(dirname(process.execPath), '../include/node'), '/usr/include/node', '/usr/local/include/node'].filter(Boolean);
const headers = candidates.find(path => existsSync(resolve(path, 'node_api.h')));
if (!headers) throw new Error('Node development headers are required; set NODE_INCLUDE_DIR');
const root = process.env.TE_NATIVE_BUILD_ROOT ?? resolve(dirname(fileURLToPath(import.meta.url)), '../../..');
const helper = process.env.TE_NATIVE_BUILD_ENV ?? resolve(root, 'scripts/native-build-env.sh');
const result = spawnSync('bash', [helper, '--cc', root,
  process.env.CXX || 'c++',
  '-std=c++17', '-O2', '-fPIC', '-shared', '-pthread', '-DNAPI_VERSION=8',
  '-DNODE_GYP_MODULE_NAME=terminal_engine_bridge', '-I', headers,
  '-I', resolve(prefix, 'include'), 'native/bridge.cc', '-o', 'native/bridge.node', '-ldl',
], { stdio: 'inherit' });
if (result.error) throw result.error;
if (result.status !== 0) process.exit(result.status ?? 1);
// The addon must not raise the minimum glibc version recorded by the native SDK.
const elf = spawnSync('readelf', ['-VW', 'native/bridge.node'], { encoding: 'utf8' });
if (elf.error) throw elf.error;
if (elf.status !== 0) throw new Error(elf.stderr || 'Cannot inspect the native addon');
const limit = record.target.minimum_glibc.split('.').map(Number);
for (const [, version] of elf.stdout.matchAll(/Name: GLIBC_([0-9.]+)/g)) {
  const parts = version.split('.').map(Number);
  const difference = Array.from({ length: Math.max(parts.length, limit.length) }, (_, i) => (parts[i] ?? 0) - (limit[i] ?? 0)).find(value => value !== 0) ?? 0;
  if (difference > 0) throw new Error(`Addon requires glibc ${version}; SDK supports ${record.target.minimum_glibc}`);
}
