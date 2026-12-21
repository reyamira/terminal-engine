// Connects Bashkit's interactive Terminal to mountLocalTerminal. Bashkit owns the
// prompt, line editing and full-screen programs; the SDK owns the screen and input.

/** `terminal` is an initialized `Terminal` from `@everruns/bashkit-wasm`. */
export function createBashkitBackend(terminal) {
  let events;
  let running = false;
  let again = false;
  let disposed = false;

  function flush() {
    if (disposed) return;
    const output = terminal.takeOutput();
    if (output.length) events.write(output);
  }

  async function pump() {
    again = true;
    if (running) return;
    running = true;
    // Bashkit has no output event, so look for partial output while a command runs.
    const partial = setInterval(flush, 50);
    try {
      while (again && !disposed) {
        again = false;
        const state = await terminal.runUntilIdle();
        flush();
        if (disposed) return;
        if (state.status === 'exited') return events.exit(state.exitCode);
      }
    } catch (error) {
      if (!disposed) events.error(String(error?.message ?? error));
    } finally { clearInterval(partial); running = false; }
  }

  return {
    start(target) { events = target; pump(); },
    send(data) {
      const bytes = new TextEncoder().encode(data);
      if (terminal.sendBytes(bytes) < bytes.length) events.error('The shell input is full. Some input was not accepted.');
      pump();
    },
    resize(columns, rows) { terminal.resize(Math.max(2, rows), Math.max(2, columns)); pump(); },
    dispose() { disposed = true; },
  };
}
