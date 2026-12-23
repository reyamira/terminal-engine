import { FrameDecoder } from './delta.js';

// Keep only identifiers across reconnects. Never queue keystrokes or credentials.
const encoder = new TextEncoder();
const legacyLimits = Object.freeze({
  maxPendingInputs: 32, maxMessageBytes: 65536, maxInputBytes: 16384,
  maxColumns: 240, maxRows: 120,
});
export class BrowserSession {
  #socket;
  #events;
  #paint;
  #decoder = new FrameDecoder();
  #limits;
  #pending = new Set();
  #seq = 0;
  #disposed = false;
  #attached = false;
  #writer = false;
  #ui;

  constructor(ui) { this.#ui = ui; }
  get canWrite() { return this.#writer; }
  get limits() { return this.#limits; }

  connect(token) {
    if (this.#socket || this.#disposed) return;
    const url = new URL('/attach', location.href);
    url.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';
    const socket = this.#socket = new WebSocket(url);
    this.#events = new AbortController();
    const { signal } = this.#events;
    this.#ui.state('connecting');
    socket.addEventListener('open', () => {
      socket.send(JSON.stringify({ type: 'attach', token, deltas: true }));
      token = '';
    }, { signal, once: true });
    socket.addEventListener('message', event => {
      try {
        this.#receive(JSON.parse(event.data));
      } catch {
        this.disconnect('Invalid session message.');
      }
    }, { signal });
    socket.addEventListener('close', () => this.disconnect(this.#attached
      ? 'Session closed. Reconnect to check outstanding input.'
      : 'Attachment failed. Check your token and the host.'), { signal });
  }

  #receive(message) {
    if (!this.#attached) {
      if (message.type !== 'attached') return this.disconnect('Attachment refused.');
      this.#attached = true;
      this.#seq = 0;
      this.#limits = Object.freeze(message.limits ?? legacyLimits);
      this.#ui.state('read-only', this.#events.signal);
      for (const id of this.#pending) this.send({ type: 'receipt', id });
      return;
    }
    switch (message.type) {
      case 'writer':
        this.#writer = message.active === true;
        this.#ui.state(this.#writer ? 'writer' : 'read-only', this.#events.signal);
        break;
      case 'frame':
        if (this.#paint !== undefined) return this.disconnect('Frame backpressure violation.');
        this.#paint = requestAnimationFrame(() => {
          this.#paint = undefined;
          try {
            const signal = this.#events.signal;
            this.#ui.render(this.#decoder.decode(message));
            if (signal.aborted) return;
            if (!this.send({ type: 'ack', frameId: message.frameId })) {
              this.disconnect('Cannot acknowledge frame.');
              return;
            }
            if (message.frameId !== undefined) this.#decoder.ack(message.frameId);
          } catch {
            this.disconnect('Cannot display this terminal frame.');
          }
        });
        break;
      case 'receipt':
        if (!this.#pending.has(message.id)) return;
        if (message.status !== 'queued') this.#pending.delete(message.id);
        this.#ui.receipt(message.status, this.#pending.size, message.id);
        break;
      case 'error':
        this.#ui.notice(message.message);
        break;
      default:
        this.disconnect('Unsupported session message.');
    }
  }

  send(message) {
    const socket = this.#socket;
    if (!this.#attached || socket?.readyState !== WebSocket.OPEN) return false;
    const input = message.type === 'input';
    const { maxMessageBytes, maxPendingInputs, maxInputBytes } = this.#limits;
    if (!this.#writer && (input || message.type === 'resize')) return false;
    if (input) {
      if (message.text && encoder.encode(message.text).length > maxInputBytes) {
        this.#ui.notice('Input exceeds the host byte limit. Nothing was sent.');
        return false;
      }
      if (this.#pending.size >= maxPendingInputs || socket.bufferedAmount > maxMessageBytes) {
        this.#ui.notice('Input busy. This event was not sent.');
        return false;
      }
      message = { ...message, id: crypto.randomUUID(), seq: this.#seq + 1 };
    }
    const payload = JSON.stringify(message);
    if (payload.length > maxMessageBytes ||
        (payload.length * 3 > maxMessageBytes && encoder.encode(payload).length > maxMessageBytes)) {
      this.#ui.notice('Message too large. Nothing was sent.');
      return false;
    }
    if (socket.bufferedAmount > Math.max(131072, maxMessageBytes * 2)) {
      this.disconnect('Connection congested. Check outstanding input before continuing.');
      return false;
    }
    socket.send(payload);
    if (input) {
      this.#seq = message.seq;
      this.#pending.add(message.id);
      this.#ui.receipt('sent', this.#pending.size, message.id);
    }
    return true;
  }

  disconnect(reason = '') {
    if (!this.#socket) return;
    this.#events.abort();
    if (this.#paint !== undefined) cancelAnimationFrame(this.#paint);
    this.#paint = undefined;
    this.#socket.close();
    this.#socket = undefined;
    this.#decoder.reset();
    this.#limits = undefined;
    this.#writer = this.#attached = false;
    this.#ui.state('disconnected');
    if (this.#pending.size) this.#ui.receipt('unresolved', this.#pending.size);
    this.#ui.notice(reason);
  }

  dispose() {
    // Make disposal final before notifying application callbacks.
    this.#disposed = true;
    this.disconnect();
    this.#pending.clear();
  }
}
