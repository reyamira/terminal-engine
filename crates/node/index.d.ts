/// <reference lib="esnext.disposable" />

export type ErrorCode = 'INVALID_INPUT' | 'INVALID_DATA' | 'INVALID_CONDITION' | 'CLOSED' |
  'BUSY' | 'OVERLOADED' | 'CANCELLED' | 'TIMED_OUT' | 'ALREADY_COMPLETED' |
  'STALE_REVISION' | 'ENGINE_STATE' | 'LIMIT_EXCEEDED' | 'UNSUPPORTED' | 'REJECTED' |
  'IO' | 'NATIVE' | 'INTERNAL' | 'DEADLINE_OVERFLOW' | 'PENDING_OUTPUT' |
  'DEVICE_LOST' | 'RECOVERY_REQUIRED' | 'OUT_OF_MEMORY' |
  'INPUT_EXCEEDS_BUDGET' | 'SIGNAL_GAP' | 'EVENT_GAP' | 'REENTRANT_CALL' | 'OUTPUT_OVERFLOW';
export class EngineError extends Error {
  readonly code: ErrorCode;
  constructor(code: ErrorCode, message: string, options?: ErrorOptions);
}
export interface SpawnOptions {
  /** Literal executable; no shell expansion. Use an explicit shell to execute shell commands. */
  program: string;
  arguments?: string[];
  columns?: number;
  rows?: number;
  workingDirectory?: string;
  environment?: Record<string, string>;
  inheritEnvironment?: boolean;
  /** Opt-in raw output retention. Default 0 disables it. Maximum 64 MiB and 4096 events.
   * takeEvents() reports OUTPUT_OVERFLOW after overflow; snapshots remain available.
   * Raw output can include secrets and echoed input. */
  outputLimit?: number;
}
export interface RevisionGuard { frame?: bigint; output?: bigint; signal?: bigint }
export interface Observation {
  sessionId: string;
  text: string;
  revision: bigint;
  outputRevision: bigint;
  signalRevision: bigint;
  columns: number;
  rows: number;
  alive: boolean;
  outputDrained: boolean;
  exitCode?: number;
  synchronizedOutput: boolean;
  synchronizationEpoch: bigint;
}
/** Admission evidence only. Do not retry admitted input after a later wait fails. */
export interface InputReceipt { readonly sessionId: string; readonly start: bigint; readonly end: bigint }
export interface InputDelivery {
  acceptedBytes: bigint;
  deliveredBytes: bigint;
  state: 'pending' | 'delivered' | 'closed';
}
export type OutputEvent = { sequence: bigint } & (
  { kind: 'output'; bytes: Uint8Array } | { kind: 'resize'; columns: number; rows: number } |
  { kind: 'exit'; exitCode: number } | { kind: 'drained' }
);
export interface WaitOptions { signal?: AbortSignal }
/** One owner thread per terminal. All engine requests and joins run outside the JS event loop.
 * Await shutdown() in finally to deterministically stop the child and release its PTY.
 * Concurrent calls can complete in any order; await calls whose order matters.
 * One native wait can be active per session. */
export class Session {
  private constructor();
  static spawn(options: SpawnOptions): Promise<Session>;
  send(bytes: Uint8Array, guard?: RevisionGuard): Promise<InputReceipt>;
  /** Send committed text, or the native Enter key when enter is true. */
  key(text: string, enter?: boolean, guard?: RevisionGuard): Promise<InputReceipt>;
  paste(bytes: Uint8Array, guard?: RevisionGuard): Promise<void>;
  inputDelivery(receipt: InputReceipt): Promise<InputDelivery>;
  observe(): Promise<Observation>;
  read(scope?: string, format?: string): Promise<string>;
  resize(columns: number, rows: number): Promise<void>;
  /** Native serde Condition JSON. Decimal u64 values must remain exact in the supplied JSON. */
  wait(conditionJson: string, timeoutMs: number, options?: WaitOptions): Promise<Observation>;
  waitText(text: string, timeoutMs: number, options?: WaitOptions): Promise<Observation>;
  /** Includes final PTY EOF and output ingestion, not just process termination. */
  waitExit(timeoutMs: number, options?: WaitOptions): Promise<Observation>;
  takeEvents(): Promise<OutputEvent[]>;
  /** Idempotent. Cancels an active wait and joins the owner before resolving. */
  shutdown(): Promise<void>;
  [Symbol.asyncDispose](): Promise<void>;
}
