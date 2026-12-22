import { existsSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { spawnSync } from 'node:child_process';

if (process.platform !== 'linux' || process.arch !== 'x64') throw new Error('This SDK package requires Linux x64');
const prefix = process.env.TERMINAL_ENGINE_SDK_PREFIX;
if (!prefix) throw new Error('Set TERMINAL_ENGINE_SDK_PREFIX to the extracted native SDK');
const candidates = [process.env.NODE_INCLUDE_DIR, resolve(dirname(process.execPath), '../include/node'), '/usr/include/node', '/usr/local/include/node'].filter(Boolean);
const headers = candidates.find(path => existsSync(resolve(path, 'node_api.h')));
if (!headers) throw new Error('Node development headers are required; set NODE_INCLUDE_DIR');
const result = spawnSync(process.env.CXX || 'c++', [
  '-std=c++17', '-O2', '-fPIC', '-shared', '-pthread', '-DNAPI_VERSION=8',
  '-DNODE_GYP_MODULE_NAME=terminal_engine_bridge', '-I', headers,
  '-I', resolve(prefix, 'include'), 'native/bridge.cc', '-o', 'native/bridge.node', '-ldl',
], { stdio: 'inherit' });
if (result.error) throw result.error;
if (result.status !== 0) process.exit(result.status ?? 1);
