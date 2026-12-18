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
export type SemanticCapture = 'disabled' | 'metadata' | 'full';
export type ReplyPolicy = 'native' | 'host_managed' | 'disabled';
export interface TerminalSettings {
  semanticCapture?: SemanticCapture;
  replyPolicy?: ReplyPolicy;
  titleReportEnabled?: boolean;
  clipboardRead?: boolean;
  clipboardWrite?: boolean;
  /** Resource limit only; does not grant clipboard access. */
  clipboardWriteMaxBytes?: bigint;
  /** Required when semanticCapture is 'full'. */
  fullCaptureConsent?: boolean;
  /** Decoded image bytes per screen. Omit for native defaults; 0n disables images.
   * Setting a budget does not grant host resource access. */
  imageStorageLimit?: bigint;
  /** Permit image reads from host files. Default false. */
  imageFileAccess?: boolean;
  /** Permit image reads and deletion of validated temporary files. Default false. */
  imageTempFileAccess?: boolean;
  /** Permit image reads and unlinking of shared-memory objects. Default false. */
  imageSharedMemoryAccess?: boolean;
}
/** Zero disables retained entries, not live evidence. */
export interface RetentionSettings {
  commandCapacity?: bigint;
  promptCapacity?: bigint;
  signalCapacity?: bigint;
  timelineCapacity?: bigint;
}
export interface OwnerSettings {
  /** Must be positive. */
  mailboxCapacity?: bigint;
  /** Must be positive. */
  requestsPerTurn?: bigint;
  /** Checked between requests; an active request is indivisible. */
  requestTimeBudgetMs?: bigint;
}
export interface EffectiveTerminalSettings extends Omit<Required<TerminalSettings>, 'imageStorageLimit'> {
  /** Effective native image budget, or null when no limit is reported. */
  imageStorageLimit: bigint | null;
}
export interface EffectiveConfiguration {
  terminal: EffectiveTerminalSettings;
  retention: Required<RetentionSettings>;
  owner: Required<OwnerSettings>;
  pendingOperationLimit: bigint;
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
  terminal?: TerminalSettings;
  retention?: RetentionSettings;
  owner?: OwnerSettings;
  /** Positive pending wait/interaction capacity. Default 1n. */
  pendingOperationLimit?: bigint;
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
 * Pending waits share pendingOperationLimit; the default permits one wait. */
export class Session {
  private constructor();
  static spawn(options: SpawnOptions): Promise<Session>;
  send(bytes: Uint8Array, guard?: RevisionGuard): Promise<InputReceipt>;
  /** Send committed text, or the native Enter key when enter is true. */
  key(text: string, enter?: boolean, guard?: RevisionGuard): Promise<InputReceipt>;
  paste(bytes: Uint8Array, guard?: RevisionGuard): Promise<void>;
  inputDelivery(receipt: InputReceipt): Promise<InputDelivery>;
  /** Effective native launch policies, including omitted defaults. */
  effectiveConfiguration(): Promise<EffectiveConfiguration>;
  /** Send terminal reply bytes only under replyPolicy 'host_managed'. */
  submitHostReply(bytes: Uint8Array): Promise<void>;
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
