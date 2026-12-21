/** An initialized LiveTerminal instance. The caller owns and frees it after unmounting. */
export interface LocalTerminal {
  feed(data: Uint8Array): void;
  frame(): string;
  resize(columns: number, rows: number): void;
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

export interface LocalTerminalOptions {
  /** A separate output element inside root. It must not contain the input textarea. */
  viewport: HTMLElement;
  terminal: LocalTerminal;
  backend: LocalBackend;
  /** Receive the current frame at mount and after output or resize, once per animation frame. */
  onFrame(json: string): void;
  onExit?(code: number): void;
  /** Receive backend errors and rejected pastes. Exceptions from synchronous API calls propagate. */
  onError?(message: string): void;
}

export interface LocalTerminalMount {
  focus(): void;
  resize(columns: number, rows: number): void;
  /** Stop the backend and remove owned controls. Does not free the caller's terminal. */
  dispose(): void;
}

/** Mount without moving focus. Shift+Tab leaves terminal input; wheel events retain page scrolling. */
export function mountLocalTerminal(root: HTMLElement, options: LocalTerminalOptions): LocalTerminalMount;
