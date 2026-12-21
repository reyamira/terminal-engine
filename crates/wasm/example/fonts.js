// Font files for the WebGPU renderer. The browser never gives WASM its own fonts.
const signatures = { 0x00010000: true, 0x4f54544f: true, 0x74727565: true, 0x74746366: true };

/** A font did not load or is not usable. `source` identifies it, and `cause` has the reason. */
export class FontLoadError extends Error {
  constructor(source, cause) {
    super(`A terminal font did not load: ${cause.message}`, { cause });
    this.name = 'FontLoadError';
    this.source = source;
  }
}

async function read(source) {
  if (typeof source === 'function') source = await source();
  if (typeof source === 'string' || source instanceof URL) {
    const response = await fetch(source);
    if (!response.ok) throw new Error(`${source} returned ${response.status}`);
    source = await response.arrayBuffer();
  }
  const bytes = ArrayBuffer.isView(source) ? new Uint8Array(source.buffer, source.byteOffset, source.byteLength) : new Uint8Array(source);
  const tag = bytes.length > 4 ? new DataView(bytes.buffer, bytes.byteOffset).getUint32(0) : 0;
  if (!signatures[tag]) throw new Error('Fonts must be uncompressed TrueType or OpenType files. Convert WOFF and WOFF2 files, and let HTTP compress them');
  return bytes;
}

/** Loads required fonts first, and each optional font when its characters appear. */
export class FontSet {
  #entries;
  #check;
  #loading = new Set();

  /** `check` throws for bytes that the renderer cannot use. */
  constructor(fonts, check) {
    this.#check = check;
    if (!fonts?.length) throw new TypeError('Supply at least one font');
    this.#entries = fonts.map(font => {
      const plain = typeof font === 'string' || typeof font === 'function' || font instanceof URL || font instanceof ArrayBuffer || ArrayBuffer.isView(font);
      const { source, ranges } = plain ? { source: font } : font;
      return { source, ranges, bytes: null, failed: false };
    });
    if (this.#entries[0].ranges) throw new TypeError('The first font must not have ranges, because it sets the cell size');
  }

  async #load(entry) {
    try {
      const bytes = await read(entry.source);
      this.#check(bytes);
      entry.bytes = bytes;
    } catch (error) {
      entry.failed = true;
      throw new FontLoadError(entry.source, error);
    }
  }

  /** Only the first font is essential. Text stays readable without the others. */
  async loadRequired(failed) {
    await Promise.all(this.#entries.map(async (entry, index) => {
      if (entry.ranges) return;
      try { await this.#load(entry); }
      catch (error) { if (index === 0) throw error; failed(error); }
    }));
  }

  get primary() { return this.#entries[0].bytes; }
  get files() { return this.#entries.flatMap(entry => entry.bytes ?? []); }
  /** True while an optional font could still be needed. */
  get deferred() { return this.#entries.some(entry => !entry.bytes && !entry.failed && !this.#loading.has(entry)); }

  /** Let failed fonts load again when they are requested. */
  retry() { for (const entry of this.#entries) entry.failed = false; }

  /** Start loading fonts whose ranges contain a code point. Failed fonts wait for `retry`. */
  request(codePoints, loaded, failed) {
    for (const entry of this.#entries) {
      if (entry.bytes || entry.failed || this.#loading.has(entry)) continue;
      if (entry.ranges && !entry.ranges.some(([first, last]) => codePoints.some(code => code >= first && code <= last))) continue;
      this.#loading.add(entry);
      this.#load(entry).finally(() => this.#loading.delete(entry)).then(loaded, failed);
    }
  }
}

/** Characters that usually need a Japanese font, including full-width forms. */
export const JAPANESE_RANGES = Object.freeze([[0x2e80, 0x30ff], [0x31f0, 0x33ff], [0x3400, 0x4dbf], [0x4e00, 0x9fff],
  [0xf900, 0xfaff], [0xfe30, 0xfe4f], [0xff00, 0xffef], [0x20000, 0x3134f]].map(Object.freeze));
