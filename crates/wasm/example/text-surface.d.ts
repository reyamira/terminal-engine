import type { LiveTerminal } from './pkg/terminal_engine_wasm.js';
import type { TerminalSurface } from './local.js';

/** Plain text without colors, images or application graphics, for browsers without WebGPU. */
export function createTextSurface(options: {
  viewport: HTMLElement;
  terminal: LiveTerminal;
  font?: { family?: string; size?: number; lineHeight?: number };
}): TerminalSurface;
