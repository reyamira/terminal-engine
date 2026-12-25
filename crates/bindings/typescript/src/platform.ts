import { join } from 'node:path';

/** Load the native bridge of this package. The bridge loads the shared C library beside it. */
export function loadBridge(): unknown {
  const { header } = process.report.getReport() as { header: { glibcVersionRuntime?: string } };
  if (process.platform !== 'linux' || process.arch !== 'x64' || !header.glibcVersionRuntime) {
    throw new Error(`@terminal-engine/node requires Linux x64 with glibc, not ${process.platform} ${process.arch}`);
  }
  return require(join(__dirname, '..', 'native', 'bridge.node'));
}
