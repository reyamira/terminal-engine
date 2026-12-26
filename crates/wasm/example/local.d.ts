import type { LiveTerminal } from './pkg/terminal_engine_wasm.js';

/** An initialized LiveTerminal instance. The caller owns and frees it after unmounting. */
export interface LocalTerminal extends Pick<LiveTerminal, 'bracketedPaste' | 'encodeKey' | 'encodeMouse' | 'encodePaste'> {
  feed(data: Uint8Array): void;
  frame(): string;
  resize(columns: number, rows: number): void;
}

/** What a mount needs from a renderer. The SDK provides WebGPU and plain text surfaces. */
export interface TerminalSurface {
  /** Size for a CSS box and return the grid that fits, or null for an empty box. */
  fit(width: number, height: number): { columns: number; rows: number } | null;
  render(): boolean;
  /** The cell under a pointer, or null to leave selection to the browser. */
  cellAt(clientX: number, clientY: number): { column: number; row: number; outside: -1 | 0 | 1 } | null;
  /** CSS pixels relative to the element marked `data-terminal-grid`. */
  cellBox(column: number, row: number): { left: number; top: number; width: number; height: number };
  focused: boolean;
  /** Set by the mount. The surface calls it when it needs a new draw. */
  onInvalidate: (() => void) | null;
  /** Milliseconds until the surface needs another draw, or null. */
  readonly nextDeadline?: number | null;
  /** Pause screen updates, not terminal output. Call onInvalidate when this changes. */
  readonly suspended?: boolean;
  dispose(): void;
}

export interface LocalBackend {
  start(events: {
    write(data: Uint8Array): void;
    exit(code: number): void;
    error(message: string): void;
  }): void;
  send(data: string): void;
  resize(columns: number, rows: number): void;
  dispose(): void;
}

interface LocalTerminalBase {
  /** A separate output element inside root. It must not contain the input textarea. */
  viewport: HTMLElement;
  backend: LocalBackend;
  onExit?(code: number): void;
  /** Receive backend errors and rejected pastes. Exceptions from synchronous API calls propagate. */
  onError?(message: string): void;
}

/** The application draws JSON frames. */
export interface LocalTerminalOptions extends LocalTerminalBase {
  terminal: LocalTerminal;
  surface?: undefined;
  /** Receive the current frame at mount and after output or resize, once per animation frame. */
  onFrame(json: string): void;
  captureScroll?: false;
}

/**
 * The surface draws. The mount follows the viewport's size, scrolls, selects,
 * copies, places IME text, and keeps readable text for assistive technology.
 */
export interface LocalSurfaceOptions extends LocalTerminalBase {
  terminal: LiveTerminal;
  /** The caller disposes the surface after unmounting. */
  surface: TerminalSurface;
  onFrame?(json: string): void;
  /** Use the wheel and Shift+PageUp for history. Defaults to true; false keeps page scrolling. */
  captureScroll?: boolean;
}

export interface LocalTerminalMount {
  focus(): void;
  resize(columns: number, rows: number): void;
  /** Stop the backend and remove owned controls. Does not free the caller's terminal. */
  dispose(): void;
}

/** Mount without moving focus. Shift+Tab leaves terminal input. Without a surface, wheel events scroll the page. */
export function mountLocalTerminal(root: HTMLElement, options: LocalTerminalOptions | LocalSurfaceOptions): LocalTerminalMount;
