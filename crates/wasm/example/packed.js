// The only decoder of the layout written by src/packed.rs. Change both together.
const VERSION = 1;
const CHANGES = ['none', 'state', 'partial', 'full'];
const CURSORS = ['block', 'bar', 'underline', 'hollow'];
const MOUSE = ['none', 'x10', 'normal', 'button', 'any'];
const LAYERS = ['belowBackground', 'belowText', 'aboveText'];
const PLACEMENT_WORDS = 16;
const CLUSTER = 0x80000000;

/** Words per cell in `frame.cells`. */
export const CELL_WORDS = 4;
/** Bits of `cellFlags`. The underline style sits above them as a three-bit number. */
export const FLAG = Object.freeze({ bold: 1, italic: 2, faint: 4, blink: 8, inverse: 16,
  invisible: 32, strikethrough: 64, overline: 128 });

export const cellWidth = (cells, at) => (cells[at + 1] >>> 24) & 3;
export const cellHasBackground = (cells, at) => (cells[at + 1] & (1 << 26)) !== 0;
export const cellHasUnderlineColor = (cells, at) => (cells[at + 1] & (1 << 27)) !== 0;
export const cellSelected = (cells, at) => (cells[at + 1] & (1 << 28)) !== 0;
export const cellForeground = (cells, at) => cells[at + 1] & 0xffffff;
export const cellBackground = (cells, at) => cells[at + 2] & 0xffffff;
export const cellUnderlineColor = (cells, at) => cells[at + 3] & 0xffffff;
export const cellFlags = (cells, at) => cells[at + 2] >>> 24;
export const cellUnderline = (cells, at) => (cells[at + 3] >>> 24) & 7;

/** The cell's grapheme, or an empty string for a blank cell. */
export function cellText(frame, at) {
  const first = frame.cells[at];
  if (first === 0) return '';
  if (first < CLUSTER) return String.fromCodePoint(first);
  const start = first - CLUSTER;
  return String.fromCodePoint(...frame.clusters.subarray(start + 1, start + 1 + frame.clusters[start]));
}

function decodePlacements(words) {
  const placements = [];
  for (let at = 0; at < words.length; at += PLACEMENT_WORDS) {
    const signed = offset => words[at + offset] | 0;
    placements.push({
      imageId: words[at], layer: LAYERS[words[at + 1]], z: signed(2),
      column: signed(3), row: signed(4), offsetX: words[at + 5], offsetY: words[at + 6],
      width: words[at + 7], height: words[at + 8],
      sourceX: words[at + 9], sourceY: words[at + 10],
      sourceWidth: words[at + 11], sourceHeight: words[at + 12],
      placementId: words[at + 13], generation: words[at + 15] * 2 ** 32 + words[at + 14],
    });
  }
  return placements;
}

function decode(terminal) {
  const header = terminal.frameHeader();
  if (header[0] !== VERSION) throw new Error('The terminal SDK and its WASM module do not match');
  const cursor = header[12];
  const modes = header[18];
  return {
    change: CHANGES[header[1]],
    revision: header[3] * 2 ** 32 + header[2],
    columns: header[4], rows: header[5], cellWidth: header[6], cellHeight: header[7],
    cursor: {
      column: header[10], row: header[11], visible: (cursor & 1) !== 0, blinking: (cursor & 2) !== 0,
      wideTail: (cursor & 4) !== 0, color: cursor & 8 ? header[13] : null, style: CURSORS[(cursor >> 4) & 3],
    },
    foreground: header[14], background: header[15],
    scroll: { total: header[16], offset: header[17] },
    modes: {
      alternateScreen: (modes & 1) !== 0, bracketedPaste: (modes & 2) !== 0,
      applicationCursor: (modes & 4) !== 0, alternateScroll: (modes & 8) !== 0,
      mouseTracking: MOUSE[(modes >> 4) & 7], mouseSgr: (modes & 128) !== 0,
    },
    changedRows: terminal.frameRows(), cells: terminal.frameCells(), clusters: terminal.frameClusters(),
    placements: header[9] ? decodePlacements(terminal.framePlacements()) : null,
  };
}

/**
 * Follows one terminal at its own pace. Several readers can share a terminal.
 * The revision advances only after `consume` returns, so a failed draw is
 * repeated, and a resize or a missed revision arrives as a full frame.
 */
export class FrameReader {
  #terminal;
  #revision = 0;

  constructor(terminal) { this.#terminal = terminal; }
  get revision() { return this.#revision; }
  /** Request a full frame next, for example after losing drawing state. */
  invalidate() { this.#revision = 0; }

  /**
   * Call `consume(frame)` when something changed. The packed arrays in the frame
   * borrow WASM memory: use them before returning, and do not call the terminal
   * until then, except to read image pixels. Returns the kind of change.
   */
  read(consume) {
    if (this.#terminal.updateFrame(this.#revision) === 0) return 'none';
    const frame = decode(this.#terminal);
    consume(frame);
    this.#revision = frame.revision;
    return frame.change;
  }
}
