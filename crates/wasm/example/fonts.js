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

function includesCode(ranges, code) {
  for (const [first, last] of ranges) {
    if (code >= first && code <= last) return true;
  }
  return false;
}

/** Read each rendered row without copying its code points. */
export function visitRenderedRows(text, visit) {
  for (let start = 0; start < text.length;) {
    const row = text[start++];
    const count = text[start++];
    const end = start + count;
    if (visit(row, start, end) === false) return;
    start = end;
  }
}

/** Loads required fonts first, and each optional font when its characters appear. */
export class FontSet {
  #entries;
  #check;
  #revision = 0;
  #installedRevision = 0;

  /** `check` throws for bytes that the renderer cannot use. */
  constructor(fonts, check) {
    this.#check = check;
    if (!fonts?.length) throw new TypeError('Supply at least one font');
    this.#entries = fonts.map(font => {
      const plain = typeof font === 'string' || typeof font === 'function' || font instanceof URL || font instanceof ArrayBuffer || ArrayBuffer.isView(font);
      const { source, ranges } = plain ? { source: font } : font;
      return { source, ranges, bytes: null, failed: false, loading: false, revision: 0 };
    });
    if (this.#entries[0].ranges) throw new TypeError('The first font must not have ranges, because it sets the cell size');
  }

  async #read(entry) {
    try {
      const bytes = await read(entry.source);
      this.#check(bytes);
      return bytes;
    } catch (error) {
      throw new FontLoadError(entry.source, error);
    }
  }

  #loaded(entry, bytes) {
    entry.bytes = bytes;
    entry.revision = ++this.#revision;
  }

  /** Only the first font is essential. Text stays readable without the others. */
  async loadRequired(failed) {
    await Promise.all(this.#entries.map(async (entry, index) => {
      if (entry.ranges) return;
      try { this.#loaded(entry, await this.#read(entry)); }
      catch (error) {
        entry.failed = true;
        if (index === 0) throw error;
        failed(error);
      }
    }));
  }

  get primary() { return this.#entries[0].bytes; }
  get files() { return this.#entries.flatMap(entry => entry.bytes ?? []); }
  /** True while a ranged font can still be requested. */
  get deferred() {
    for (const entry of this.#entries) {
      if (entry.ranges?.length && this.#requestable(entry)) return true;
    }
    return false;
  }
  get installedRevision() { return this.#installedRevision; }

  /** Record the files after the renderer accepts them, not when their bytes arrive. */
  markInstalled() { this.#installedRevision = this.#revision; }

  get hasMissingFonts() {
    return this.#entries.some(entry => !entry.revision || entry.revision > this.#installedRevision);
  }

  /** Collect dependencies that the renderer has not yet used. */
  collectDependencies(code, dependencies) {
    for (const entry of this.#entries) {
      if (entry.revision && entry.revision <= this.#installedRevision) continue;
      if (!entry.ranges || includesCode(entry.ranges, code)) (dependencies ??= new Set()).add(entry);
    }
    return dependencies;
  }

  /** A loaded dependency is still pending if this frame predates its pixels. */
  coverageStatus(dependencies, submittedRevision) {
    let pending = false;
    for (const entry of dependencies) {
      if (entry.failed) return 'failed';
      if (!entry.revision || entry.revision > submittedRevision) pending = true;
    }
    return pending ? 'pending' : 'settled';
  }

  /** Let failed fonts load again when they are requested. */
  retry() { for (const entry of this.#entries) entry.failed = false; }

  requestUnranged(loaded, failed) {
    for (const entry of this.#entries) {
      if (!entry.ranges) this.#request(entry, loaded, failed);
    }
  }

  /** Match new rendered text without keeping viewport dependencies. */
  requestRendered(text, loaded, failed) {
    if (!text.length) return;
    let remaining = 0;
    for (const entry of this.#entries) {
      if (entry.ranges?.length && this.#requestable(entry)) remaining++;
    }
    if (!remaining) return;
    visitRenderedRows(text, (_row, start, end) => {
      for (let at = start; at < end; at++) {
        const code = text[at];
        for (const entry of this.#entries) {
          if (!entry.ranges?.length || !this.#requestable(entry) || !includesCode(entry.ranges, code)) continue;
          this.#request(entry, loaded, failed);
          if (--remaining === 0) return false;
        }
      }
    });
  }

  requestDependencies(dependencies, loaded, failed) {
    for (const entry of dependencies) this.#request(entry, loaded, failed);
  }

  #requestable(entry) { return !entry.bytes && !entry.failed && !entry.loading; }

  #request(entry, loaded, failed) {
    if (!this.#requestable(entry)) return;
    entry.loading = true;
    Promise.resolve().then(() => this.#read(entry)).then(bytes => {
      entry.loading = false;
      this.#loaded(entry, bytes);
      loaded();
    }, error => {
      entry.loading = false;
      entry.failed = true;
      failed(error);
    });
  }
}

/** Characters that usually need a Japanese font, including full-width forms. */
export const JAPANESE_RANGES = Object.freeze([[0x2e80, 0x30ff], [0x31f0, 0x33ff], [0x3400, 0x4dbf], [0x4e00, 0x9fff],
  [0xf900, 0xfaff], [0xfe30, 0xfe4f], [0xff00, 0xffef], [0x20000, 0x3134f]].map(Object.freeze));
