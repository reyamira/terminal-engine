// Rasterizes graphemes with the browser's own fonts and fallback, one slot per cell span.
const NONE = Object.freeze({ x: 0xffff, y: 0xffff, color: false });
const INITIAL_SIZE = 1024;
const MAX_SIZE = 4096;

/** Thrown when a slot does not fit. The renderer resets the atlas and redraws. */
export class AtlasFullError extends Error {}

const fontString = ({ family, weight = 'normal', boldWeight = 'bold' }, pixels, bold, italic) =>
  `${italic ? 'italic ' : ''}${bold ? boldWeight : weight} ${pixels}px ${family}`;

/** Whole-pixel cell metrics, so cells and box-drawing glyphs meet without seams. */
export function measureFont(font, pixelRatio) {
  const pixels = font.size * pixelRatio;
  const context = new OffscreenCanvas(1, 1).getContext('2d');
  context.font = fontString(font, pixels, false, false);
  const box = context.measureText('M');
  const natural = box.fontBoundingBoxAscent + box.fontBoundingBoxDescent;
  const cellWidth = Math.max(1, Math.round(box.width));
  const cellHeight = Math.max(1, Math.ceil(font.lineHeight ? font.lineHeight * pixels : natural));
  const baseline = Math.round((cellHeight - natural) / 2 + box.fontBoundingBoxAscent);
  const line = Math.max(1, Math.round(pixels / 14));
  return { cellWidth, cellHeight, baseline, line, underline: Math.min(baseline + line, cellHeight - 3 * line), pixels };
}

/** Block elements are exact cell fractions; font versions leave visible seams. */
function fillBlock(context, code, width, height) {
  const fill = (left, top, right, bottom) => {
    const x = Math.round(left * width);
    const y = Math.round(top * height);
    context.fillRect(x, y, Math.round(right * width) - x, Math.round(bottom * height) - y);
  };
  if (code === 0x2580) fill(0, 0, 1, 0.5);
  else if (code <= 0x2588) fill(0, 1 - (code - 0x2580) / 8, 1, 1);
  else if (code <= 0x258f) fill(0, 0, (0x2590 - code) / 8, 1);
  else if (code === 0x2590) fill(0.5, 0, 1, 1);
  else if (code <= 0x2593) {
    context.globalAlpha = (code - 0x2590) / 4;
    fill(0, 0, 1, 1);
    context.globalAlpha = 1;
  } else if (code === 0x2594) fill(0, 0, 1, 1 / 8);
  else if (code === 0x2595) fill(7 / 8, 0, 1, 1);
  else {
    // Upper left, upper right, lower left, lower right.
    const quadrants = [0b0010, 0b0001, 0b1000, 0b1011, 0b1001, 0b1110, 0b1101, 0b0100, 0b0110, 0b0111][code - 0x2596];
    if (quadrants & 8) fill(0, 0, 0.5, 0.5);
    if (quadrants & 4) fill(0.5, 0, 1, 0.5);
    if (quadrants & 2) fill(0, 0.5, 0.5, 1);
    if (quadrants & 1) fill(0.5, 0.5, 1, 1);
  }
}

export class GlyphAtlas {
  #device;
  #font;
  #metrics;
  #context;
  #slots = new Map();
  #x = 0;
  #y = 0;

  constructor(device, font, metrics) {
    this.#device = device;
    this.#font = font;
    this.#metrics = metrics;
    const canvas = new OffscreenCanvas(metrics.cellWidth * 2, metrics.cellHeight);
    this.#context = canvas.getContext('2d', { willReadFrequently: true });
    this.#allocate(Math.min(INITIAL_SIZE, device.limits.maxTextureDimension2D));
  }

  #allocate(size) {
    this.texture?.destroy();
    this.texture = this.#device.createTexture({ label: 'terminal glyphs', size: [size, size],
      format: 'rgba8unorm-srgb', usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST });
    this.#slots.clear();
    this.#x = this.#y = 0;
  }

  /** Forget every slot, growing first. Every visible cell must then be looked up again. */
  reset() {
    const limit = Math.min(MAX_SIZE, this.#device.limits.maxTextureDimension2D);
    this.#allocate(Math.min(limit, this.texture.width * 2));
  }

  /** `key` identifies the text; numbers are code points and strings are clusters. */
  slot(key, text, bold, italic, span) {
    const style = (bold ? 1 : 0) | (italic ? 2 : 0) | (span - 1) << 2;
    const id = typeof key === 'number' ? key + style * 0x200000 : `${style}${key}`;
    const known = this.#slots.get(id);
    if (known) return known;
    const slot = this.#rasterize(text, bold, italic, span);
    this.#slots.set(id, slot);
    return slot;
  }

  #rasterize(text, bold, italic, span) {
    const { cellWidth, cellHeight, baseline, pixels } = this.#metrics;
    const context = this.#context;
    const width = cellWidth * span;
    context.clearRect(0, 0, cellWidth * 2, cellHeight);
    context.fillStyle = '#fff';
    const code = text.codePointAt(0);
    if (code >= 0x2580 && code <= 0x259f) fillBlock(context, code, width, cellHeight);
    else {
      context.font = fontString(this.#font, pixels, bold, italic);
      const advance = context.measureText(text).width;
      // A fallback face can be wider than its cells. Squeeze it instead of clipping.
      const scale = advance > width + 1 ? width / advance : 1;
      context.setTransform(scale, 0, 0, 1, Math.max(0, Math.round((width - advance * scale) / 2)), 0);
      context.fillText(text, 0, baseline);
      context.resetTransform();
    }
    const { data } = context.getImageData(0, 0, width, cellHeight);
    let visible = false;
    let color = false;
    for (let at = 0; at < data.length; at += 4) {
      if (data[at + 3] === 0) continue;
      visible = true;
      // Text was painted white, so any other opaque color came from a color font.
      if (data[at + 3] > 32 && Math.min(data[at], data[at + 1], data[at + 2]) < 240) { color = true; break; }
    }
    if (!visible) return NONE;
    const size = this.texture.width;
    if (this.#x + width > size) { this.#x = 0; this.#y += cellHeight; }
    if (width > size || this.#y + cellHeight > size) throw new AtlasFullError('The glyph atlas is full');
    const slot = { x: this.#x, y: this.#y, color };
    this.#device.queue.writeTexture({ texture: this.texture, origin: [slot.x, slot.y] }, data,
      { bytesPerRow: width * 4 }, [width, cellHeight]);
    this.#x += width;
    return slot;
  }

  destroy() { this.texture.destroy(); }
}
