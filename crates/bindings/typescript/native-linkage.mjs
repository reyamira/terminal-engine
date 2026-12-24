import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';

const elfMachines = { x86_64: 62, aarch64: 183 };
const machoCpus = { x86_64: 0x01000007, aarch64: 0x0100000c };

export function compareVersions(left, right) {
  return left.localeCompare(right, 'en', { numeric: true });
}
function readelf(option, path) {
  const result = spawnSync('readelf', [option, path], { encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(result.stderr || `Cannot inspect ${path}`);
  return result.stdout;
}
function elf(path, data, architecture) {
  if (data.readUInt32BE(0) !== 0x7f454c46 || data[4] !== 2 || data[5] !== 1
      || data.readUInt16LE(16) !== 3 || data.readUInt16LE(18) !== elfMachines[architecture]) {
    throw new Error(`${path} is not a little-endian ${architecture} ELF shared object`);
  }
  const dynamic = readelf('-dW', path);
  if (/\((RPATH|RUNPATH)\)/.test(dynamic)) throw new Error(`${path} must not set a library search path`);
  // On ARM64, libgcc names some of its own symbols GLIBC_2.0, also in Alpine.
  const versions = readelf('-VW', path).split(/(?=\bFile: )/)
    .filter(provider => !provider.startsWith('File: libgcc_s.so.1')).join('');
  const newest = library => [...versions.matchAll(new RegExp(`Name: ${library}_([0-9.]+)`, 'g'))]
    .map(match => match[1]).sort(compareVersions).at(-1);
  const minimumGlibc = newest('GLIBC');
  const minimumGlibcxx = newest('GLIBCXX');
  return {
    needed: [...dynamic.matchAll(/\(NEEDED\).*\[([^\]]+)\]/g)].map(match => match[1]),
    ...(minimumGlibc && { minimumGlibc }),
    ...(minimumGlibcxx && { minimumGlibcxx }),
  };
}
/** Read Mach-O load commands directly, because Linux hosts can also package macOS targets. */
function macho(path, data, architecture) {
  if (data.readUInt32LE(0) !== 0xfeedfacf || data.readUInt32LE(4) !== machoCpus[architecture]) {
    throw new Error(`${path} is not a thin ${architecture} Mach-O file`);
  }
  const needed = [];
  let minimumMacos;
  let offset = 32;
  for (let index = data.readUInt32LE(16); index > 0; index--) {
    // The high bit marks commands that the loader must understand.
    const command = data.readUInt32LE(offset) & 0x7fffffff;
    const size = data.readUInt32LE(offset + 4);
    if (command === 0x1c) throw new Error(`${path} must not set a library search path`);
    if ([0x0c, 0x18, 0x1f].includes(command)) { // LC_LOAD_DYLIB, _WEAK_DYLIB and _REEXPORT_DYLIB
      const start = offset + data.readUInt32LE(offset + 8);
      needed.push(data.toString('utf8', start, data.indexOf(0, start)));
    }
    const version = { 0x32: 12, 0x24: 8 }[command]; // LC_BUILD_VERSION and LC_VERSION_MIN_MACOSX
    if (version) {
      const packed = data.readUInt32LE(offset + version);
      minimumMacos = `${packed >>> 16}.${(packed >>> 8) & 0xff}`;
    }
    offset += size;
  }
  if (!minimumMacos) throw new Error(`${path} has no minimum macOS version`);
  return { needed, minimumMacos };
}
/** Check the binary format and return its dynamic libraries and minimum system version. */
export function linkage(path, { os, architecture }) {
  return (os === 'darwin' ? macho : elf)(path, readFileSync(path), architecture);
}
