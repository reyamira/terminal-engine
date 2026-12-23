// Run through browser.mjs. This exercises the real WebSocket endpoint and renderer.
export async function checkInteractive(token) {
  const assert = (value, message) => { if (!value) throw new Error(message); };
  const { createView } = await import('/view.js');
  const wasm = await import('/pkg/terminal_engine_wasm.js');
  const exports = await wasm.default();
  const target = document.createElement('div');
  target.className = 'terminal-viewport';
  document.body.append(target);
  let callbacks = 0;
  const memory = [];
  try {
    for (let batch = 0; batch < 4; batch++) {
      for (let cycle = 0; cycle < 10; cycle++) {
        const controller = new AbortController();
        const view = createView({ terminal: target, send: () => { callbacks++; }, signal: controller.signal });
        try {
          const frame = { columns: 24, rows: 4, ansi: '\x1b[31mretained\x1b[0m\x1b[?25h', images: [] };
          await view.render(frame);
          const node = target.querySelector('.terminal-row').firstChild;
          const selection = window.getSelection();
          const range = document.createRange();
          range.selectNodeContents(node);
          selection.removeAllRanges();
          selection.addRange(range);
          const selected = selection.toString();
          await view.render(frame);
          assert(target.querySelector('.terminal-row').firstChild === node, 'Unchanged frame replaced selectable text');
          assert(selection.toString() === selected, 'Unchanged frame lost selection');
          await view.render({ columns: 16, rows: 2, ansi: '\x1b[?25lnew', images: [] });
          assert(target.querySelectorAll('.terminal-row').length === 2, 'Resize retained stale rows');
          assert(!target.textContent.includes('retained') && target.textContent.includes('new'), 'Complete frame retained stale cells');
          assert(target.querySelector('[data-terminal-cursor]').hidden, 'Hidden cursor remained visible');
        } finally {
          controller.abort();
          view.dispose();
        }
        const before = callbacks;
        target.dispatchEvent(new WheelEvent('wheel', { deltaY: 100, bubbles: true }));
        window.dispatchEvent(new Event('resize'));
        document.fonts.dispatchEvent(new Event('loadingdone'));
        assert(target.childElementCount === 0 && callbacks === before, 'Disposed view retained nodes or callbacks');
      }
      memory.push(exports.memory.buffer.byteLength);
    }
  } finally { target.remove(); }
  assert(Math.max(...memory.slice(1)) - Math.min(...memory.slice(1)) <= 2 * 1024 * 1024,
    `Released view WASM memory did not plateau: ${memory}`);

  const { BrowserSession } = await import('/connection.js');
  const WebSocketClass = window.WebSocket;
  const captured = [];
  let uiCallbacks = 0;
  let rendered;
  const firstRender = new Promise(accept => { rendered = accept; });
  const session = new BrowserSession({
    state(mode) {
      uiCallbacks++;
      // An embedder may reconnect from a state callback, but never during disposal.
      if (mode === 'disconnected') session.connect(token);
    },
    notice() { uiCallbacks++; }, receipt() { uiCallbacks++; },
    render() { uiCallbacks++; rendered(); },
  });
  window.WebSocket = class extends WebSocketClass {
    constructor(...args) { super(...args); captured.push(this); }
  };
  let deadline;
  try {
    session.connect(token);
    await Promise.race([firstRender, new Promise((_, reject) => {
      deadline = setTimeout(() => reject(new Error('BrowserSession did not render')), 6000);
    })]);
    session.dispose();
    const before = uiCallbacks;
    captured[0].dispatchEvent(new MessageEvent('message', { data: '{"type":"attached"}' }));
    captured[0].dispatchEvent(new Event('close'));
    session.connect(token);
    await new Promise(requestAnimationFrame);
    assert(uiCallbacks === before && captured.length === 1, 'Disposed session invoked callbacks or reconnected');
  } finally {
    clearTimeout(deadline);
    session.dispose();
    for (const socket of captured) socket.close();
    window.WebSocket = WebSocketClass;
  }

  // Two default mounts must not share a writer, paste prompt, or disposable DOM.
  const { mountTerminal } = await import('/client.js');
  const roots = [document.createElement('div'), document.createElement('div')];
  document.body.append(...roots);
  const ready = roots.map(() => Promise.withResolvers());
  const clients = await Promise.all(roots.map((root, i) => mountTerminal(root, {
    onResize: ready[i].resolve,
    onNotice: message => { if (message) ready[i].reject(new Error(message)); },
  })));
  try {
    for (const client of clients) client.connect(token);
    await Promise.race([Promise.all(ready.map(r => r.promise)), new Promise((_, reject) => {
      deadline = setTimeout(() => reject(new Error('Embedded clients did not render')), 6000);
    })]);
    for (const client of clients) {
      assert(!client.canWrite && client.resize(80, 24) === false, 'Observer resized a PTY');
      assert(client.limits.maxInputBytes === 8192 && client.limits.maxColumns === 280, 'Host limits lost');
    }
    clients[0].dispose();
    assert(!roots[0].childElementCount && roots[1].querySelector('.terminal-row'), 'Disposal crossed mounts');
  } finally {
    clearTimeout(deadline);
    for (const client of clients) client.dispose();
    for (const root of roots) root.remove();
  }

  // Lose receipts after real PTY delivery, then recover identifiers without input replay.
  const recoveryEvents = new EventTarget();
  const recoveryFrames = [];
  const recoveryReceipts = new Map();
  const recoverySockets = [];
  const wire = [];
  let loseReceipts = true;
  const update = () => recoveryEvents.dispatchEvent(new Event('update'));
  const waitFor = predicate => new Promise((accept, reject) => {
    const deadline = setTimeout(() => {
      recoveryEvents.removeEventListener('update', check);
      reject(new Error('BrowserSession recovery deadline'));
    }, 6000);
    const check = () => {
      if (!predicate()) return;
      clearTimeout(deadline);
      recoveryEvents.removeEventListener('update', check);
      accept();
    };
    recoveryEvents.addEventListener('update', check);
    check();
  });
  const recovery = new BrowserSession({
    state: update,
    notice: update,
    render(frame) { recoveryFrames.push(frame); update(); },
    receipt(status, pending, id) {
      if (id) recoveryReceipts.set(id, status);
      update();
    },
  });
  window.WebSocket = class extends WebSocketClass {
    constructor(...args) {
      super(...args);
      recoverySockets.push(this);
      this.addEventListener('message', event => {
        if (loseReceipts && JSON.parse(event.data).type === 'receipt') event.stopImmediatePropagation();
      });
      this.addEventListener('close', update);
    }
    send(payload) { wire.push(JSON.parse(payload)); super.send(payload); }
  };
  try {
    recovery.connect(token);
    await waitFor(() => recoveryFrames.length > 0);
    assert(recovery.send({ type: 'claim' }), 'Recovery client could not claim writer');
    await waitFor(() => recovery.canWrite);
    const marker = `recovery-${crypto.randomUUID()}`;
    assert(recovery.send({ type: 'input', kind: 'text', text: marker }), 'Recovery text was not sent');
    assert(recovery.send({ type: 'input', kind: 'key', code: 'Enter', key: 'Enter',
      action: 'press', modifiers: 0, text: '' }), 'Recovery Enter was not sent');
    await waitFor(() => recoveryFrames.at(-1).ansi.includes(marker));
    const inputs = wire.filter(message => message.type === 'input');
    assert(inputs.length === 2 && inputs.every(message => recoveryReceipts.get(message.id) === 'sent'),
      'Receipt loss did not leave both delivered input identifiers unresolved');
    recovery.disconnect();
    await waitFor(() => recoverySockets[0].readyState === WebSocketClass.CLOSED);
    loseReceipts = false;
    const framesBeforeReconnect = recoveryFrames.length;
    recovery.connect(token);
    await waitFor(() => recoveryFrames.length > framesBeforeReconnect
      && inputs.every(message => recoveryReceipts.get(message.id) === 'written'));
    assert(!recovery.canWrite && !recovery.send({ type: 'input', kind: 'text', text: 'forbidden' })
      && !recovery.send({ type: 'resize', columns: 40, rows: 10 }),
    'Reconnect restored input or resize authority');
    assert(wire.filter(message => message.type === 'input').length === inputs.length
      && inputs.every(input => wire.some(message => message.type === 'receipt' && message.id === input.id)),
    'Reconnect replayed input instead of querying receipts');
    assert(recoveryFrames.at(-1).ansi.split(marker).length === 2, 'Reconnect duplicated a PTY effect');
    assert(recovery.send({ type: 'claim' }), 'Reconnect could not request a fresh writer claim');
    await waitFor(() => recovery.canWrite);
    const resumedMarker = `resumed-${crypto.randomUUID()}`;
    assert(recovery.send({ type: 'input', kind: 'text', text: resumedMarker }), 'New writer input was not sent');
    const resumed = wire.findLast(message => message.type === 'input');
    await waitFor(() => recoveryReceipts.get(resumed.id) === 'written');
    assert(resumed.seq === 1, 'New connection did not restart input sequencing');
    assert(recovery.send({ type: 'input', kind: 'key', code: 'Enter', key: 'Enter',
      action: 'press', modifiers: 0, text: '' }), 'New writer Enter was not sent');
    await waitFor(() => recoveryFrames.at(-1).ansi.includes(resumedMarker));
  } finally {
    window.WebSocket = WebSocketClass;
    recovery.dispose();
    await waitFor(() => recoverySockets.every(socket => socket.readyState === WebSocketClass.CLOSED));
  }

  const endpoint = new URL('/attach', location.href);
  endpoint.protocol = 'ws:';
  const sockets = [];
  const peer = async () => {
    const socket = new WebSocket(endpoint);
    sockets.push(socket);
    const messages = [];
    const listeners = new Set();
    socket.addEventListener('message', event => { messages.push(JSON.parse(event.data)); for (const update of listeners) update(); });
    const wait = predicate => new Promise((accept, reject) => {
      const deadline = setTimeout(() => { listeners.delete(check); reject(new Error(`Protocol deadline: ${messages.map(m => m.type).join(',')}`)); }, 6000);
      const check = () => {
        const found = messages.find(predicate);
        if (found) { clearTimeout(deadline); listeners.delete(check); accept(found); }
      };
      listeners.add(check);
      check();
    });
    await new Promise((accept, reject) => { socket.addEventListener('open', accept, { once: true }); socket.addEventListener('error', reject, { once: true }); });
    const send = value => socket.send(JSON.stringify(value));
    send({ type: 'attach', token });
    await wait(message => message.type === 'attached');
    return { socket, messages, send, wait };
  };
  try {
    const writer = await peer();
    const initial = await writer.wait(message => message.type === 'frame');
    assert(initial.ansi.includes('READY'), 'Initial complete viewport lost PTY output');
    assert(initial.images.length > 0, 'Kitty graphics did not reach browser frame');
    assert(!JSON.stringify(initial).includes('/tmp/'), 'Frame disclosed a host temporary path');
    writer.send({ type: 'claim' });
    await writer.wait(message => message.type === 'writer' && message.active);
    const observer = await peer();
    await observer.wait(message => message.type === 'frame');
    observer.send({ type: 'claim' });
    await observer.wait(message => message.type === 'writer' && !message.active);
    const { createGraphics } = await import('/graphics.js');
    const graphicsTarget = document.createElement('div');
    const graphics = createGraphics({ terminal: graphicsTarget });
    let pixel;
    try {
      graphics.render([{ ...initial.images[0], x: 0, y: 0 }], { columns: 24, rows: 4, cellWidth: 8, cellHeight: 16 });
      const canvas = graphicsTarget.querySelector('[data-graphics-layer="aboveText"]');
      pixel = Array.from(canvas.getContext('2d').getImageData(1, 1, 1, 1).data);
      assert(pixel.join(',') === '255,0,0,255', `Native RGBA graphics rendered wrong pixels: ${pixel}`);
      graphics.render([], { columns: 24, rows: 4, cellWidth: 8, cellHeight: 16 });
      assert(canvas.getContext('2d').getImageData(1, 1, 1, 1).data[3] === 0, 'Complete frame retained deleted image pixels');
    } finally { graphics.dispose(); }
    const id = crypto.randomUUID();
    const marker = `protocol-${crypto.randomUUID()}`;
    writer.send({ type: 'input', kind: 'text', id, seq: 1, text: marker });
    const receipt = await writer.wait(message => message.type === 'receipt' && message.id === id && message.status !== 'queued');
    assert(receipt.status === 'written', `Input receipt failed: ${receipt.status}`);
    writer.send({ type: 'input', kind: 'text', id, seq: 1, text: marker });
    writer.send({ type: 'receipt', id });
    const enterId = crypto.randomUUID();
    writer.send({ type: 'input', kind: 'key', id: enterId, seq: 2, code: 'Enter', key: 'Enter', action: 'press', modifiers: 0, text: '' });
    const entered = await writer.wait(message => message.type === 'receipt' && message.id === enterId && message.status !== 'queued');
    assert(entered.status === 'written', `Native Enter receipt failed: ${entered.status}`);
    // Resize has a backend notification, which also gives a deterministic backpressure barrier.
    writer.send({ type: 'resize', columns: 72, rows: 18 });
    const resized = await peer();
    const geometry = await resized.wait(message => message.type === 'frame');
    assert(geometry.columns === 72 && geometry.rows === 18, 'PTY resize did not reach complete frame');
    assert(writer.messages.filter(message => message.type === 'frame').length === 1, 'Peer received multiple unacknowledged frames');
    writer.send({ type: 'ack' });
    const output = await writer.wait(message => message.type === 'frame' && message.ansi.includes(marker));
    assert(output.ansi.split(marker).length === 2, 'Duplicate receipt identifier executed input twice');
    const closed = new Promise(accept => writer.socket.addEventListener('close', accept, { once: true }));
    writer.socket.close();
    await closed;
    observer.send({ type: 'claim' });
    await observer.wait(message => message.type === 'writer' && message.active);
    observer.send({ type: 'receipt', id });
    const recovered = await observer.wait(message => message.type === 'receipt' && message.id === id && message.status !== 'queued');
    assert(recovered.status === 'written', `Reconnect lost committed input receipt: ${recovered.status}`);
    return { viewCycles: 40, releasedViewWasmBytes: memory, disposedCallbacks: 0,
      protocol: 'attach, writer exclusion, input, duplicate receipt, backpressure, resize, reconnect passed',
      receiptRecovery: 'lost receipts resolved read-only without replay; fresh writer input passed',
      graphics: { count: initial.images.length, pixel, deletion: 'canvas cleared' }, frameModes: {
        mouseTracking: initial.mouseTracking, mouseSgr: initial.mouseSgr, bracketedPaste: initial.bracketedPaste,
      } };
  } finally { for (const socket of sockets) socket.close(); }
}
