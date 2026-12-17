import { readdir, mkdir, copyFile, writeFile } from 'node:fs/promises';
import { dirname, join, basename, isAbsolute } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';

/** Collect the exact nested workspace's dependency notices, including napi-rs. */
export async function stageRustLicenses(manifestPath, target, destination) {
  const result = spawnSync('cargo', ['metadata', '--format-version', '1', '--locked', '--offline',
    '--filter-platform', target, '--manifest-path', manifestPath], {
    encoding: 'utf8', maxBuffer: 32 * 1024 * 1024,
  });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(result.stderr || 'cargo metadata failed');
  const metadata = JSON.parse(result.stdout);
  const resolved = new Set(metadata.resolve.nodes.map(node => node.id));
  const packages = metadata.packages.filter(pkg => resolved.has(pkg.id));
  packages.sort((a, b) => a.name.localeCompare(b.name) || a.version.localeCompare(b.version));
  const inventory = [];
  for (const pkg of packages) {
    const directory = dirname(pkg.manifest_path);
    const entries = await readdir(directory, { withFileTypes: true });
    const files = entries.filter(entry => entry.isFile() && /^(licen[cs]e|copying|notice)([-_.]|$)/i.test(entry.name))
      .map(entry => join(directory, entry.name));
    if (pkg.license_file) {
      const file = isAbsolute(pkg.license_file) ? pkg.license_file : join(directory, pkg.license_file);
      if (!files.includes(file)) files.push(file);
    }
    if (!files.length && pkg.repository?.replace(/\.git$/, '') === 'https://github.com/napi-rs/napi-rs') {
      files.push(fileURLToPath(new URL('../licenses/NAPI-MIT', import.meta.url)));
    }
    if (!files.length && pkg.license === 'MPL-2.0') {
      files.push(fileURLToPath(new URL('../../native/libghostty-vt-sys/licenses/MPL-2.0', import.meta.url)));
    }
    if (!files.length) {
      for (const entry of entries) {
        if (entry.isFile() && /^readme([_.-]|$)/i.test(entry.name)) files.push(join(directory, entry.name));
      }
    }
    const relative = 'rust/' + pkg.name + '-' + pkg.version;
    await mkdir(join(destination, relative), { recursive: true });
    for (const file of files) await copyFile(file, join(destination, relative, basename(file)));
    inventory.push({ name: pkg.name, version: pkg.version, source: pkg.source ?? 'workspace',
      license: pkg.license, repository: pkg.repository, files: files.map(file => relative + '/' + basename(file)) });
  }
  await writeFile(join(destination, 'rust-inventory.json'), JSON.stringify({ schema: 1, packages: inventory }, null, 2) + '\n');
}
