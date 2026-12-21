import type { LiveTerminal } from './pkg/terminal_engine_wasm.js';
import type { TerminalSurface } from './local.js';

export interface TerminalFont {
  /** CSS font family list. The browser supplies fallback, for example for Japanese. */
  family: string;
  /** CSS pixels. */
  size: number;
  /** Multiple of the size. Defaults to the font's own height, so box drawing connects. */
  lineHeight?: number;
  weight?: string | number;
  boldWeight?: string | number;
}

/** Colors are 0xRRGGBB. */
export interface TerminalTheme {
  /** Null follows the terminal's cursor color, then its foreground. */
  cursor?: number | null;
  selectionBackground?: number;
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

export interface TerminalScene {
  /** Record passes here. Do not finish or submit it. */
  readonly encoder: GPUCommandEncoder;
  /** Attach with `loadOp: 'load'`. Contents are premultiplied. */
  readonly view: GPUTextureView;
  readonly format: typeof PAINT_FORMAT;
  readonly geometry: GridGeometry;
  readonly time: number;
}

export interface WebGpuSurfaceOptions {
  canvas: HTMLCanvasElement;
  terminal: LiveTerminal;
  /** Share an application device. The application then owns loss recovery and disposal. */
  device?: GPUDevice;
  format?: 'bgra8unorm' | 'rgba8unorm';
  font?: Partial<TerminalFont>;
  theme?: TerminalTheme;
  /** CSS pixels around the grid. */
  padding?: number;
  /** Draw application graphics under the cells. Cells with a default background are transparent. */
  below?(scene: TerminalScene): void;
  /** Draw application graphics over the cells, before effects. */
  above?(scene: TerminalScene): void;
  /** Trusted WGSL. See `setEffects`. */
  effects?: string[];
  /** Create application pipelines here. Called at the start and after each recovery. */
  onDevice?(device: GPUDevice): void;
  onDeviceLost?(info: { reason: GPUDeviceLostReason; message: string; recovering: boolean }): void;
  /** A failed recovery, or an image that the GPU cannot hold. */
  onError?(error: Error): void;
}

export interface WebGpuSurface extends TerminalSurface {
  readonly device: GPUDevice;
  /** False between device loss and recovery. Rendering is then a no-op. */
  readonly ready: boolean;
  readonly geometry: GridGeometry;
  /** Draw when something changed. `time` is seconds for effects and application passes. */
  render(options?: { time?: number }): boolean;
  /** Draw again although the terminal did not change. Call it for each animation frame. */
  invalidate(): void;
  /**
   * Replace the effect chain. Each source defines
   * `fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32>`. Never pass
   * terminal output or other untrusted text. Invalid WGSL keeps the previous chain.
   */
  setEffects(sources: string[]): Promise<void>;
  setTheme(theme: TerminalTheme): void;
  /** Resolves to the grid that now fits. Call without arguments after a web font loads. */
  setFont(font?: Partial<TerminalFont>): Promise<{ columns: number; rows: number } | null>;
  /** Rebuild after losing an application device. */
  recover(device?: GPUDevice): Promise<void>;
}

export const PAINT_FORMAT: 'rgba8unorm-srgb';

export class WebGpuUnavailableError extends Error {
  readonly code: 'unsupported' | 'no-adapter' | 'no-device';
}

/** Rejects with `WebGpuUnavailableError`, before using the canvas, when no GPU is available. */
export function createWebGpuSurface(options: WebGpuSurfaceOptions): Promise<WebGpuSurface>;
