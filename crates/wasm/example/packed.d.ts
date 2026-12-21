import type { LiveTerminal } from './pkg/terminal_engine_wasm.js';

export type FrameChange = 'none' | 'state' | 'partial' | 'full';
export type ImageLayer = 'belowBackground' | 'belowText' | 'aboveText';

export interface TerminalModes {
  readonly alternateScreen: boolean;
  readonly bracketedPaste: boolean;
  readonly applicationCursor: boolean;
  readonly alternateScroll: boolean;
  readonly mouseTracking: 'none' | 'x10' | 'normal' | 'button' | 'any';
  readonly mouseSgr: boolean;
}

export interface ImagePlacement {
  readonly imageId: number;
  readonly placementId: number;
  /** Changes with the pixels. Cache textures by image ID and generation. */
  readonly generation: number;
  readonly layer: ImageLayer;
  readonly z: number;
  /** Viewport cell of the top-left corner. Negative when it is scrolled out. */
  readonly column: number;
  readonly row: number;
  /** Pixel values use the terminal's cell size. */
  readonly offsetX: number;
  readonly offsetY: number;
  readonly width: number;
  readonly height: number;
  readonly sourceX: number;
  readonly sourceY: number;
  readonly sourceWidth: number;
  readonly sourceHeight: number;
}

export interface PackedFrame {
  readonly change: Exclude<FrameChange, 'none'>;
  readonly revision: number;
  readonly columns: number;
  readonly rows: number;
  readonly cellWidth: number;
  readonly cellHeight: number;
  readonly cursor: {
    readonly column: number;
    readonly row: number;
    readonly visible: boolean;
    readonly blinking: boolean;
    readonly wideTail: boolean;
    readonly color: number | null;
    readonly style: 'block' | 'bar' | 'underline' | 'hollow';
  };
  /** Colors are 0xRRGGBB. */
  readonly foreground: number;
  readonly background: number;
  /** Rows including history, and the absolute row at the top of the viewport. */
  readonly scroll: { readonly total: number; readonly offset: number };
  readonly modes: TerminalModes;
  /** Viewport rows present in `cells`, ascending. Borrowed WASM memory. */
  readonly changedRows: Uint32Array;
  /** `columns * CELL_WORDS` words for each changed row. Borrowed WASM memory. */
  readonly cells: Uint32Array;
  /** Borrowed WASM memory. Read it with `cellText`. */
  readonly clusters: Uint32Array;
  /** The complete visible list in paint order, or null when it did not change. */
  readonly placements: ImagePlacement[] | null;
}

export type PackedTerminal = Pick<LiveTerminal, 'updateFrame' | 'frameHeader' | 'frameRows' | 'frameCells'
  | 'frameClusters' | 'framePlacements'>;

export class FrameReader {
  constructor(terminal: PackedTerminal);
  readonly revision: number;
  /** Request a full frame next, for example after losing drawing state. */
  invalidate(): void;
  /**
   * Calls `consume` when something changed. Use the borrowed arrays before returning,
   * and before reading image pixels. The revision advances only if `consume` returns.
   */
  read(consume: (frame: PackedFrame) => void): FrameChange;
}

export const CELL_WORDS: 4;
export const FLAG: Readonly<Record<'bold' | 'italic' | 'faint' | 'blink' | 'inverse' | 'invisible' | 'strikethrough' | 'overline', number>>;
/** `at` is the index of the cell's first word. */
export function cellText(frame: PackedFrame, at: number): string;
/** 1, 2 for the start of wide text, or 0 for the cell that wide text covers. */
export function cellWidth(cells: Uint32Array, at: number): 0 | 1 | 2;
export function cellForeground(cells: Uint32Array, at: number): number;
export function cellBackground(cells: Uint32Array, at: number): number;
export function cellHasBackground(cells: Uint32Array, at: number): boolean;
export function cellSelected(cells: Uint32Array, at: number): boolean;
export function cellFlags(cells: Uint32Array, at: number): number;
/** 0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed. */
export function cellUnderline(cells: Uint32Array, at: number): number;
export function cellHasUnderlineColor(cells: Uint32Array, at: number): boolean;
export function cellUnderlineColor(cells: Uint32Array, at: number): number;
