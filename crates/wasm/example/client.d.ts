export type ConnectionState = 'disconnected' | 'connecting' | 'read-only' | 'writer';
export type ReceiptStatus = 'sent' | 'queued' | 'written' | 'interrupted' | 'rejected' | 'unknown' | 'unresolved';

export interface BrowserLimits {
  readonly maxPendingInputs: number;
  readonly maxMessageBytes: number;
  readonly maxInputBytes: number;
  readonly maxColumns: number;
  readonly maxRows: number;
  readonly maxPeers?: number;
  readonly maxReceipts?: number;
  readonly graphicsStorageBytes?: number;
  readonly graphicsInlineBytes?: number;
  readonly maxImageEdge?: number;
  readonly maxGraphicsPlacements?: number;
  readonly maxViewportPixels?: number;
  readonly maxFrameBytes?: number;
}

export interface TerminalOptions {
  viewport?: HTMLElement;
  input?: HTMLTextAreaElement;
  pasteControls?: {
    dialog: HTMLDialogElement;
    preview: HTMLElement;
    confirm: HTMLButtonElement;
    cancel: HTMLButtonElement;
  };
  onState?(state: ConnectionState): void;
  onNotice?(message: string): void;
  onReceipt?(status: ReceiptStatus, pending: number, id?: string): void;
  onResize?(columns: number, rows: number): void;
  onLimits?(limits: BrowserLimits): void;
}

export interface BrowserTerminal {
  readonly canWrite: boolean;
  readonly limits: BrowserLimits | undefined;
  connect(token: string): void;
  disconnect(): void;
  /** True means the request was sent. Wait for the writer state before typing. */
  claimWriter(): boolean;
  focus(): void;
  resize(columns: number, rows: number): boolean;
  dispose(): void;
}

export function mountTerminal(root: HTMLElement, options?: TerminalOptions): Promise<BrowserTerminal>;
