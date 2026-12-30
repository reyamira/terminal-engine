import type { LiveTerminal, LiveTerminalOptions } from './pkg/terminal_engine_wasm.js';
import type { WebGpuDeviceRequest } from './pkg-webgpu/terminal_engine_webgpu.js';
import type { TerminalSurface } from './local.js';

export type { WebGpuDeviceRequest };
/** An uncompressed TrueType or OpenType file: a URL, bytes, or a function that supplies either. */
export type FontSource = string | URL | ArrayBuffer | ArrayBufferView
  | (() => string | URL | ArrayBuffer | ArrayBufferView | Promise<string | URL | ArrayBuffer | ArrayBufferView>);

/**
 * The first font sets the cell size and draws text. Later fonts are fallbacks, in
 * order, and supply bold or italic faces of the same family. With `ranges`, a font
 * loads only after one of its characters appears.
 */
export type TerminalFont = FontSource | {
  source: FontSource;
  /** Inclusive code point pairs. The first font cannot have ranges. */
  ranges?: readonly (readonly [number, number])[];
};
export const JAPANESE_RANGES: readonly (readonly [number, number])[];

export interface TerminalFontOptions {
  /** CSS pixels. Defaults to 16. */
  size?: number;
  /** Multiple of the size. Defaults to the font's own height. */
  lineHeight?: number;
  ligatures?: boolean;
}

/** Colors are 0xRRGGBB. Terminal programs and the host set text colors with OSC sequences. */
export interface TerminalTheme {
  selectionBackground?: number;
  /** Null uses the renderer's default. */
  selectionForeground?: number | null;
  /** From 0 to 1. Applies to the default background, not to colored cells. */
  backgroundOpacity?: number;
}

/** Canvas pixels. Cells start at the origin. */
export interface GridGeometry {
  readonly columns: number;
  readonly rows: number;
  readonly cellWidth: number;
  readonly cellHeight: number;
  readonly originX: number;
  readonly originY: number;
  readonly width: number;
  readonly height: number;
  readonly pixelRatio: number;
}

/** The last complete terminal grid actually submitted to the GPU. Frozen with its geometry. */
export interface SubmittedFrame {
  /** Increases for this surface across device recovery. */
  readonly revision: number;
  readonly geometry: GridGeometry;
}

/** A rectangle in application workspace pixels, not canvas backing pixels. */
export interface WorkspaceRect {
  readonly left: number;
  readonly top: number;
  readonly width: number;
  readonly height: number;
}

export interface Placement {
  /** Use `submittedFrame.geometry`, not a pending fit. */
  readonly geometry: GridGeometry;
  /** The complete displayed canvas content rectangle, before clipping. */
  readonly rect: WorkspaceRect;
  /** An optional visible rectangle in the same workspace coordinates. */
  readonly clip?: WorkspaceRect;
}

export interface WorkspacePoint {
  readonly x: number;
  readonly y: number;
  readonly visible: boolean;
}

/** Fractional coordinates relative to the top-left cell origin. */
export interface GridCell {
  readonly column: number;
  readonly row: number;
}

export type GlyphCoverageFontState = 'pending' | 'settled' | 'failed';

/** Complete submitted glyph alpha before pane occlusion; excludes non-glyph graphics. */
export interface GlyphCoverageFrame extends SubmittedFrame {
  /** Relevant font load state, not proof that the fonts contain every character. */
  readonly fonts: GlyphCoverageFontState;
}

export interface GlyphCoverageOptions {
  /** Coalesced microtask notification. Read `lease.current` for the new state. */
  onChange?(): void;
}

export interface GlyphCoverageLease {
  /** Null until a complete mask is submitted, after invalidation, or after disposal. */
  readonly current: GlyphCoverageFrame | null;
  /** Release interest. The last lease immediately frees the shared mask. Idempotent. */
  dispose(): void;
}

/** Valid only during the synchronous standalone draw that returned it. */
export interface GlyphCoverageSample extends GlyphCoverageFrame {
  /** Sample `.r` from this `r8unorm` mask. Do not retain the view. */
  readonly view: GPUTextureView;
}

export interface HostScene {
  readonly device: GPUDevice;
  /** Shared by both layers and submitted by the SDK. Do not finish it. */
  readonly encoder: GPUCommandEncoder;
  /** A transparent layer with the size of `geometry`. Attach it with `loadOp: 'load'`. */
  readonly view: GPUTextureView;
  readonly format: typeof PAINT_FORMAT;
  readonly geometry: GridGeometry;
  readonly time: number;
}

/** Standalone canvas backing dimensions, with the effective device-limited density. */
export interface WebGpuHostGeometry {
  readonly width: number;
  readonly height: number;
  readonly pixelRatio: number;
}

export interface WebGpuHostScene {
  readonly device: GPUDevice;
  /** Submitted by the SDK after `draw` returns. Do not finish or submit it. */
  readonly encoder: GPUCommandEncoder;
  /** Cleared transparent by the SDK. Attach with `loadOp: 'load'`. */
  readonly view: GPUTextureView;
  readonly format: typeof PAINT_FORMAT;
  readonly geometry: WebGpuHostGeometry;
  /** Seconds, supplied to `render` by the application. */
  readonly time: number;
  /** Synchronous draw only. Foreign pools throw; unavailable or stale-generation samples return null. */
  sample(lease: GlyphCoverageLease): GlyphCoverageSample | null;
}

export interface WebGpuHostSurfaceOptions {
  canvas: HTMLCanvasElement;
  /** Share the pool used by sampled terminal panes. */
  pool?: WebGpuPool;
  /** For a private device. Cannot be combined with `pool`. */
  deviceRequest?: WebGpuDeviceRequest;
  /** Record synchronously in linear premultiplied color, targeting `scene.format`. */
  draw(scene: WebGpuHostScene): void;
  /** Create device resources at startup and after loss. Discard stale asynchronous results. */
  onDevice?(device: GPUDevice): void | Promise<void>;
  /** Automatic recovery starts after this callback. */
  onDeviceLost?(info: { reason: GPUDeviceLostReason; message: string }): void;
  /** Defaults to `console.error`. A failed recovery can be retried with `recover`. */
  onError?(error: Error): void;
}

/** Application-owned graphics without a terminal, fonts, input, or SDK animation loop. */
export interface WebGpuHostSurface {
  readonly device: GPUDevice;
  readonly ready: boolean;
  suspended: boolean;
  /** Zero dimensions until the first resize, or while the CSS area is empty. */
  readonly geometry: WebGpuHostGeometry;
  /** Application scheduler hook. The SDK does not request animation frames. */
  onInvalidate: (() => void) | null;
  /** Required before drawing. CSS pixels; density defaults to display density and clamps to device limits. Invalid values throw RangeError. */
  resize(cssWidth: number, cssHeight: number, pixelRatio?: number): void;
  invalidate(): void;
  /** Draw only after invalidation. Return true after submission; empty, suspended and unready surfaces do not draw. */
  render(options?: { time?: number }): boolean;
  recover(): Promise<void>;
  /** Release this pool lease and canvas resources. Idempotent. */
  dispose(): void;
}

export interface CellAnimationOptions {
  /** Zero-based column in the live primary grid. */
  column: number;
  /** Live primary-grid row (negative for history), or a signed offset from the live cursor at registration. */
  row: number | { fromCursor: number };
  columns: number;
  rows: number;
  /** Positive milliseconds between frames, at most 2147483647. Defaults to 50. */
  intervalMs?: number;
  /**
   * Return exactly `rows` lines, each with exactly `columns` printable ASCII characters.
   * Optional SGR sequences are `38;2;r;g;b`, `39`, and `0`.
   * Each line, including SGR sequences, has a maximum length of `32 * columns + 16`.
   * Elapsed milliseconds use a monotonic clock and include time spent hidden.
   * Hidden cells do not call this function. Expired anchors discard it.
   */
  frame(elapsedMs: number): readonly string[];
}

export interface CellAnimation {
  /** Stop the animation and restore the printed cells. Safe to call more than once. */
  dispose(): void;
}

/**
 * Share a device and native font/glyph caches across surfaces. The last surface
 * releases the device. The pool remains reusable.
 */
export class WebGpuPool {
  constructor(deviceRequest?: WebGpuDeviceRequest);
}

export interface WebGpuSurfaceOptions {
  canvas: HTMLCanvasElement;
  /** From `createWebGpuTerminal`. */
  terminal: LiveTerminal;
  fonts: readonly TerminalFont[];
  font?: TerminalFontOptions;
  theme?: TerminalTheme;
  /** CSS pixels around the grid. */
  padding?: number;
  /** Draw under the cells. Cells with the default background show this layer. An omitted layer uses no GPU memory. */
  below?(scene: HostScene): void;
  /** Draw over the cells, before effects. An omitted layer uses no GPU memory. */
  above?(scene: HostScene): void;
  /** Trusted WGSL. See `setEffects`. */
  effects?: string[];
  /** Share a device and native caches. Omit this to use a private device. */
  pool?: WebGpuPool;
  /** Features and limits for a private device. Cannot be combined with `pool`. */
  deviceRequest?: WebGpuDeviceRequest;
  /**
   * Create host pipelines at startup and after device loss. Drawing waits for setup.
   * A new device can arrive before earlier setup finishes. Discard stale results.
   */
  onDevice?(device: GPUDevice): void | Promise<void>;
  /** Recovery starts by itself after this call. */
  onDeviceLost?(info: { reason: GPUDeviceLostReason; message: string }): void;
  /**
   * A failed recovery (retry with `recover`), a cell animation error, or a
   * `FontLoadError` after the first font (retry with `retryFonts`). Defaults to `console.error`.
   */
  onError?(error: Error): void;
}

export interface WebGpuSurface extends TerminalSurface {
  /** Created by the engine and replaced by recovery. */
  readonly device: GPUDevice;
  /** False between device loss and recovery. Rendering is then a no-op. */
  readonly ready: boolean;
  /**
   * Stop drawing and animation deadlines. Defaults to false. State changes invalidate
   * the surface. GPU targets stay allocated, so resuming is fast. See `evict`.
   */
  suspended: boolean;
  /**
   * Experimental. Discard the canvas contents and full-size GPU targets of a suspended
   * surface, for example a pane that stays hidden for a long time. Terminal state,
   * layout, fonts, effects and cell animations stay. Set `suspended = false` to resume.
   * The canvas is then blank until the first complete frame: `render` returns false
   * while synchronized output is held, and `nextDeadline` includes its timeout.
   * Returns true when the surface becomes evicted. Returns false when it is active,
   * already evicted or disposed. If you suspend again before the first complete frame,
   * the surface is still evicted. Another call then only discards the partial targets.
   */
  evict(): boolean;
  readonly geometry: GridGeometry;
  /** Null before the first complete submission and after eviction, loss, or disposal. Skipped draws retain it. */
  readonly submittedFrame: SubmittedFrame | null;
  /** Share a retained glyph-only mask. First interest requests a full repaint without replacing `onInvalidate`. */
  acquireGlyphCoverage(options?: GlyphCoverageOptions): GlyphCoverageLease;
  readonly nextDeadline: number | null;
  /** Anchor already printed ASCII cells. Animations change only drawn text and foreground color. */
  animateCells(options: CellAnimationOptions): CellAnimation;
  /** Draw when something changed. `time` is seconds for effects and host graphics. */
  render(options?: { time?: number }): boolean;
  /** Host graphics changed. Call it for each animation frame. */
  invalidate(): void;
  /**
   * Replace the effect chain. Each source defines
   * `fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32>`. Never pass
   * terminal output or other untrusted text. The previous effects draw until the new
   * ones are ready. Resolves to false when a later call replaced this one. Invalid
   * WGSL rejects and keeps the previous effects.
   */
  setEffects(sources: string[]): Promise<boolean>;
  setTheme(theme: TerminalTheme): void;
  /** Returns the grid that now fits. Resize the terminal to it. */
  setFont(font: TerminalFontOptions): { columns: number; rows: number } | null;
  /** Replace the font files. Resolves to the grid that now fits, or null when a later call won. */
  setFonts(fonts: readonly TerminalFont[]): Promise<{ columns: number; rows: number } | null>;
  /** Load failed fonts again, for example after the network returns. */
  retryFonts(): void;
  /** Retry a failed recovery. */
  recover(): Promise<void>;
}

/** Host pipelines that draw into a layer must target this format. */
export const PAINT_FORMAT: 'rgba8unorm-srgb';

/** A font did not load or is damaged. `createWebGpuSurface` rejects with it only for the first font. */
export class FontLoadError extends Error {
  readonly source: FontSource;
}

export class WebGpuUnavailableError extends Error {
  readonly code: 'unsupported' | 'no-adapter' | 'no-device';
}

/** Load the module early, or from another location. Checks for an adapter before downloading. */
export function loadWebGpu(source?: string | URL | Request | Response | BufferSource | WebAssembly.Module): Promise<unknown>;
/** Rejects with `WebGpuUnavailableError` before downloading the module when no GPU is available. */
export function createWebGpuTerminal(columns: number, rows: number, options?: LiveTerminalOptions): Promise<LiveTerminal>;
export function createWebGpuSurface(options: WebGpuSurfaceOptions): Promise<WebGpuSurface>;
export function createWebGpuHostSurface(options: WebGpuHostSurfaceOptions): Promise<WebGpuHostSurface>;

/** Map fractional cell coordinates. Outside grid/clip points have `visible: false`; empty placement returns null. */
export function cellToWorkspace(placement: Placement, column: number, row: number): WorkspacePoint | null;
/** Return fractional cell coordinates. Rectangles and grid bounds are half-open; outside points return null. */
export function workspaceToCell(placement: Placement, x: number, y: number): GridCell | null;
