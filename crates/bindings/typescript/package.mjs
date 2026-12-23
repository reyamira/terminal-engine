// Pack one staged tree as both deliveries of the same runtime:
//   OUTPUT/bundled  one self-contained archive for the target of SDK_PREFIX
//   OUTPUT/npm      the JavaScript package and the platform package that it selects
// With --bundle, pack only the self-contained archive, directly in OUTPUT.
import { spawnSync } from 'node:child_process';
import { mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { compareVersions, linkage } from './native-linkage.mjs';
import { nativeTarget, npmTargets } from './native-target.mjs';

// GCC 13. Systems with the SDK's glibc limit, 2.39, have this libstdc++ or a newer one.
const GLIBCXX_LIMIT = '3.4.32';
const [prefix, stage, output, mode] = process.argv.slice(2);
if (!output || (mode && mode !== '--bundle')) {
  throw new Error('Usage: node package.mjs SDK_PREFIX STAGED_PACKAGE OUTPUT_DIRECTORY [--bundle]');
}
const target = nativeTarget(prefix);
const { version } = target.record;
const { devDependencies, ...source } = JSON.parse(readFileSync(join(stage, 'package.json'), 'utf8'));
const { name, description, license, repository, engines, files } = source;
const save = (file, value) => writeFileSync(join(stage, file), JSON.stringify(value, null, 2) + '\n');

const bridge = linkage(join(stage, 'native/bridge.node'), target);
const library = linkage(join(stage, 'native', target.library), target);
const { minimum_glibc: glibc, minimum_macos: macos } = target.record.target;
// The bridge must run everywhere the library runs.
if (bridge.minimumGlibc && (!glibc || compareVersions(bridge.minimumGlibc, glibc) > 0)) {
  throw new Error(`The bridge requires glibc ${bridge.minimumGlibc}; the SDK supports ${glibc ?? 'musl'}`);
}
if (bridge.minimumMacos && compareVersions(bridge.minimumMacos, macos) > 0) {
  throw new Error(`The bridge requires macOS ${bridge.minimumMacos}; the SDK supports ${macos}`);
}
if (bridge.minimumGlibcxx && compareVersions(bridge.minimumGlibcxx, GLIBCXX_LIMIT) > 0) {
  throw new Error(`The bridge requires GLIBCXX_${bridge.minimumGlibcxx}; the limit is ${GLIBCXX_LIMIT}`);
}
save('PLATFORM.json', { schema: 1, rustTarget: target.triple, npmTarget: target.npm, nodeApi: 8, bridge, library });

const nativeFiles = ['native/bridge.node', `native/${target.library}`, 'BUILD.json', 'PLATFORM.json', 'notices'];
const platform = {
  os: [target.os], cpu: [target.cpu],
  ...(target.libc ? { libc: [target.libc === 'gnu' ? 'glibc' : 'musl'] } : {}),
};
function pack(manifest, directory, file) {
  const destination = resolve(output, directory);
  mkdirSync(destination, { recursive: true });
  save('package.json', manifest);
  const result = spawnSync('npm', ['pack', '--json', '--ignore-scripts', '--pack-destination', destination],
    { cwd: stage, encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error('npm pack failed');
  const packed = `${manifest.name.replace('@', '').replace('/', '-')}-${version}.tgz`;
  if (file) renameSync(join(destination, packed), join(destination, file));
  return join(destination, file ?? packed);
}
if (!mode) {
  pack({
    ...source, version,
    optionalDependencies: Object.fromEntries(npmTargets.map(item => [`${name}-${item}`, version])),
  }, 'npm');
  pack({
    name: `${name}-${target.npm}`, version, description: `Native ${target.npm} files for ${name}`,
    license, repository, engines, ...platform, main: 'native/bridge.node',
    files: [...files.filter(file => file.startsWith('LICENSE-')), ...nativeFiles],
  }, 'npm');
}
// Packed last, so that the staged directory stays loadable as the self-contained package.
console.log(pack({ ...source, version, ...platform, files: [...files, ...nativeFiles] }, mode ? '.' : 'bundled',
  `terminal-engine-node-${version}-${target.triple}.tgz`));
