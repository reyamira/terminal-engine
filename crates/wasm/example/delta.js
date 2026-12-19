const MAX_PARTS = 258; // At most 256 visible rows, header and cursor tail.
const MAX_ANSI_UNITS = 2 * 1024 * 1024;
const MAX_IMAGES = 1024;
const MAX_GRAPHICS_BYTES = 32 * 1024 * 1024;

function fail() { throw new Error('Invalid terminal frame baseline'); }
function id(value) { return Number.isSafeInteger(value) && value > 0; }
function index(value, length) { return Number.isSafeInteger(value) && value >= 0 && value < length; }
function dimensions(message) {
  if (!Number.isSafeInteger(message.columns) || message.columns < 1 || message.columns > 512
      || !Number.isSafeInteger(message.rows) || message.rows < 1 || message.rows > 256) fail();
}

function reconstructImages(entries, previous) {
  if (!Array.isArray(entries) || entries.length > MAX_IMAGES) fail();
  let totalBytes = 0;
  return entries.map(entry => {
    let image;
    if (typeof entry === 'number') {
      if (!previous || !index(entry, previous.length)) fail();
      image = previous[entry];
    } else {
      if (!entry || typeof entry !== 'object' || Array.isArray(entry)) fail();
      image = entry;
      if (typeof entry.rgba === 'number') {
        if (!previous || !index(entry.rgba, previous.length)) fail();
        const source = previous[entry.rgba];
        if (source.imageWidth !== entry.imageWidth || source.imageHeight !== entry.imageHeight) fail();
        image = { ...entry, rgba: source.rgba };
      }
    }
    if (typeof image.rgba !== 'string' || !Number.isSafeInteger(image.imageWidth)
        || !Number.isSafeInteger(image.imageHeight) || image.imageWidth < 1 || image.imageWidth > 8192
        || image.imageHeight < 1 || image.imageHeight > 8192) fail();
    const bytes = image.imageWidth * image.imageHeight * 4;
    totalBytes += bytes;
    if (totalBytes > MAX_GRAPHICS_BYTES || image.rgba.length !== Math.ceil(bytes / 3) * 4) fail();
    return image;
  });
}

/** Decode before painting; acknowledge only after successful paint and ACK send. */
export class FrameDecoder {
  #baseline;
  #pending;

  reset() { this.#baseline = this.#pending = undefined; }

  decode(message) {
    if (this.#pending || !message || message.type !== 'frame') fail();
    // Legacy snapshots do not participate in the delta baseline protocol.
    if (message.frameId === undefined) {
      if (typeof message.ansi !== 'string' || message.viewport !== undefined
          || message.viewportDelta !== undefined || message.baseFrame != null) fail();
      this.#baseline = undefined;
      return message;
    }
    dimensions(message);
    if (!id(message.frameId) || (this.#baseline && message.frameId <= this.#baseline.id)) fail();
    let parts;
    let previousImages;
    if (message.baseFrame === null) {
      if (!Array.isArray(message.viewport) || message.viewport.length < 2
          || message.viewport.length > Math.min(MAX_PARTS, message.rows + 2)
          || message.viewportDelta !== undefined) fail();
      parts = message.viewport;
    } else {
      const baseline = this.#baseline;
      if (!baseline || message.baseFrame !== baseline.id || message.viewport !== undefined
          || message.columns !== baseline.columns || message.rows !== baseline.rows
          || !Array.isArray(message.viewportDelta) || message.viewportDelta.length > baseline.parts.length) fail();
      parts = baseline.parts.slice();
      const changed = new Set();
      for (const change of message.viewportDelta) {
        if (!Array.isArray(change) || change.length !== 2 || !index(change[0], parts.length)
            || changed.has(change[0]) || typeof change[1] !== 'string') fail();
        changed.add(change[0]);
        parts[change[0]] = change[1];
      }
      previousImages = baseline.images;
    }
    let units = 0;
    for (const part of parts) {
      if (typeof part !== 'string') fail();
      units += part.length;
      if (units > MAX_ANSI_UNITS) fail();
    }
    const images = reconstructImages(message.images, previousImages);
    const frame = { ...message, ansi: parts.join(''), images };
    this.#pending = { id: message.frameId, columns: message.columns, rows: message.rows, parts, images };
    return frame;
  }

  ack(frameId) {
    if (!this.#pending) return frameId === undefined;
    if (frameId !== this.#pending.id) return false;
    this.#baseline = this.#pending;
    this.#pending = undefined;
    return true;
  }
}
