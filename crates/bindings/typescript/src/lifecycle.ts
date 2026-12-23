import type { Event, EventListener } from './api';
import { flushEvents } from './runtime';

/** A native operation that blocks until it has a result and that can be cancelled. */
export interface CancellableOperation<T> {
  result(): Promise<T>;
  cancel(): Promise<void>;
}
export interface WaitResultOptions { signal?: AbortSignal }
/** Await the result of a native operation, and cancel it when the signal aborts.
 * The promise settles only when the native operation does, so cancellation rejects with its
 * native error. The caller keeps the operation and must dispose it. */
export async function waitResult<T>(operation: CancellableOperation<T>, { signal }: WaitResultOptions = {}): Promise<T> {
  const cancel = () => {
    // A failed cancellation leaves the native operation, and its timeout, in effect.
    operation.cancel().catch((error: Error) => process.emitWarning(error));
  };
  if (signal?.aborted) cancel();
  else signal?.addEventListener('abort', cancel, { once: true });
  try { return await operation.result(); }
  finally { signal?.removeEventListener('abort', cancel); }
}

const maxEvents = 4096;
const maxOutputBytes = 64 * 1024 * 1024;
export interface CollectedEvent { readonly sequence: bigint; readonly event: Event }
/** An EventCollector discarded events. The terminal state stays complete: use observe(). */
export class EventOverflowError extends Error {
  override readonly name: string = 'EventOverflowError';
  readonly code = 'TERMINAL_ENGINE_EVENT_OVERFLOW';
  constructor() { super('Raw event retention exceeded; the terminal state remains usable'); }
}
/** A listener that retains one session's raw events until take() removes them.
 * Raw output can contain secrets and echoed input. */
export class EventCollector implements EventListener {
  readonly #outputLimit: number;
  #events: CollectedEvent[] = [];
  #outputBytes = 0;
  #overflowed = false;
  /** Retain at most 4,096 events and outputLimit output bytes, from 1 byte through 64 MiB. */
  constructor(outputLimit: number) {
    if (!Number.isInteger(outputLimit) || outputLimit < 1 || outputLimit > maxOutputBytes) {
      throw new RangeError(`outputLimit must be an integer from 1 through ${maxOutputBytes}`);
    }
    this.#outputLimit = outputLimit;
  }
  on_event(sequence: bigint, event: Event): void {
    if (this.#overflowed) return;
    const bytes = event.tag === 'Output' ? event.bytes.byteLength : 0;
    if (this.#events.length >= maxEvents || this.#outputBytes + bytes > this.#outputLimit) return this.on_overflow();
    this.#outputBytes += bytes;
    this.#events.push({ sequence, event });
  }
  on_overflow(): void {
    this.#overflowed = true;
    this.#events = [];
    this.#outputBytes = 0;
  }
  /** Remove and return every event that the session emitted before this call.
   * After an overflow, every call rejects with EventOverflowError. */
  async take(): Promise<CollectedEvent[]> {
    await flushEvents();
    if (this.#overflowed) throw new EventOverflowError();
    const events = this.#events;
    this.#events = [];
    this.#outputBytes = 0;
    return events;
  }
}
