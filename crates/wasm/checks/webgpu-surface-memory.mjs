// Runs in the check page with the real WebGPU backend.
export async function checkSurfaceMemory() {
  const { createWebGpuSurface, createWebGpuTerminal, PAINT_FORMAT, WebGpuPool } = await import('/webgpu.js');
  const assert = (ok, message) => { if (!ok) throw new Error(message); };
  const fonts = [await (await fetch('/fonts/latin.ttf')).arrayBuffer()];
  const pool = new WebGpuPool();
  const encoder = new TextEncoder();
  const panes = new Set();
  const background = [16, 32, 48];
  const [red, blue, green] = [[255, 0, 0], [0, 0, 255], [0, 255, 0]];
  const init = '\x1b[?25l\x1b]11;#102030\x07\x1b[2J\x1b[H';
  const startHold = '\x1b[?2026h', endHold = '\x1b[?2026l';
  const at = (x, y, [r, g, b]) => `\x1b[${y + 1};${x + 1}H\x1b[48;2;${r};${g};${b}m \x1b[0m`;
  const text = pane => JSON.parse(pane.terminal.frame()).cells
    .map(row => row.map(cell => cell.text || ' ').join('').trimEnd()).join('\n');
  const nativeNow = performance.now;
  const { createTexture } = GPUDevice.prototype;
  const { destroy } = GPUTexture.prototype;
  const { submit } = GPUQueue.prototype;
  const { unconfigure } = GPUCanvasContext.prototype;
  const textures = [];
  const track = (action, { label, width, height }) => {
    if (/^(host graphics (below|above)|terminal (output|linear paint|effect scratch))$/.test(label)) {
      textures.push({ action, label, width, height });
    }
  };
  const targets = (action, { canvas }) => textures.filter(t => t.action === action
    && t.width === canvas.width && t.height === canvas.height).map(t => t.label).sort().join(',');
  const layers = () => textures.filter(t => t.action === 'create' && t.label.startsWith('host graphics'));
  let submissions = 0;
  let unconfigures = 0;
  let reenter;
  const errors = [];
  const open = async (below, above) => {
    const canvas = document.createElement('canvas');
    const terminal = await createWebGpuTerminal(12, 4, { scrollbackLines: 20 });
    const views = {};
    let pipelines;
    const paint = (side, column) => ({ encoder, view, geometry: g }) => {
      views[side] = view;
      const pass = encoder.beginRenderPass({ colorAttachments: [{ view, loadOp: 'load', storeOp: 'store' }] });
      pass.setPipeline(pipelines[side]);
      pass.setScissorRect(g.originX + column * g.cellWidth, g.originY, 2 * g.cellWidth, g.cellHeight);
      pass.draw(3);
      pass.end();
      if (side === 'below') reenter?.();
    };
    const surface = await createWebGpuSurface({ canvas, terminal, pool, fonts, onError: error => errors.push(error),
      below: below ? paint('below', 0) : undefined, above: above ? paint('above', 1) : undefined,
      onDevice: below || above ? device => {
        const module = device.createShaderModule({ code: `
          @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
            return vec4f(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
          }
          @fragment fn below() -> @location(0) vec4f { return vec4f(1, 0, 0, 1); }
          @fragment fn above() -> @location(0) vec4f { return vec4f(0, 0, 1, 1); }` });
        pipelines = Object.fromEntries(['below', 'above'].filter(side => side === 'below' ? below : above)
          .map(entryPoint => [entryPoint, device.createRenderPipeline({ layout: 'auto', vertex: { module },
            fragment: { module, entryPoint, targets: [{ format: PAINT_FORMAT }] } })]));
      } : undefined });
    const pane = { canvas, terminal, surface, views, write: value => terminal.feed(encoder.encode(value)) };
    panes.add(pane);
    return pane;
  };
  const close = pane => { pane.surface.dispose(); pane.terminal.free(); panes.delete(pane); };
  const draw = ({ canvas, surface }, label) => {
    assert(surface.render({ time: 1 }), `${label}: expected a frame`);
    // Copy the actual WebGPU presentation before this browser task ends.
    const copy = new OffscreenCanvas(canvas.width, canvas.height).getContext('2d');
    copy.drawImage(canvas, 0, 0);
    const { originX, originY, cellWidth, cellHeight } = surface.geometry;
    return (x, y) => copy.getImageData(originX + x * cellWidth, originY + y * cellHeight, cellWidth, cellHeight).data;
  };
  const pixel = (sample, x, y, rgb, label) => {
    const cell = sample(x, y);
    assert(cell.every((value, index) => Math.abs(value - (rgb[index % 4] ?? 255)) <= 2),
      `${label} at ${x},${y}: ${cell.slice(0, 4)} is not ${rgb}`);
  };
  const ink = (sample, x, y, channel) => {
    const cell = sample(x, y);
    return cell.some((value, i) => i % 4 === channel && value > 100 && cell[i + (channel === 0 ? 1 : -1)] < 40);
  };
  GPUDevice.prototype.createTexture = function (descriptor) {
    const texture = createTexture.call(this, descriptor);
    track('create', texture);
    return texture;
  };
  GPUTexture.prototype.destroy = function () { track('destroy', this); return destroy.call(this); };
  GPUQueue.prototype.submit = function (...args) { submissions++; return submit.apply(this, args); };
  GPUCanvasContext.prototype.unconfigure = function () { unconfigures++; return unconfigure.call(this); };
  try {
    let right, left;
    for (const [below, above] of [[false, false], [true, false], [false, true], [true, true]]) {
      const sides = [below && 'below', above && 'above'].filter(Boolean);
      const label = sides.join('+') || 'neither';
      textures.length = 0;
      const pane = await open(below, above);
      const verify = stage => {
        const sample = draw(pane, `${label}, ${stage}`);
        const { width, height } = pane.canvas;
        const actual = layers();
        assert(actual.map(t => t.label).sort().join() === sides.map(side => `host graphics ${side}`).sort().join()
          && actual.every(t => t.width === width && t.height === height), `${label}, ${stage}: actual GPU layer sizes`);
        pixel(sample, 0, 0, green, `${label}, ${stage}: terminal covers below`);
        pixel(sample, 1, 0, above ? blue : below ? red : background, `${label}, ${stage}: layer order`);
        pixel(sample, 2, 0, above ? blue : background, `${label}, ${stage}: above on blank cell`);
      };
      if (!sides.length) pane.surface.device.pushErrorScope('validation');
      pane.write(init + at(0, 0, green));
      verify('initial');
      const oldViews = { ...pane.views };
      const oldWidth = pane.canvas.width;
      textures.length = 0;
      pane.terminal.resize(15, 5);
      verify('resized');
      assert(pane.canvas.width > oldWidth && sides.every(side => pane.views[side] !== oldViews[side]), `${label}: resize replaces layer views`);
      if (!sides.length) right = pane;
      else if (sides.length === 2) left = pane;
      else close(pane);
    }

    const { surface } = left;
    const oldDevice = surface.device;
    assert(oldDevice === right.surface.device && !surface.evict(), 'an active pane cannot evict the shared device or its canvas');
    await surface.setEffects(['fn postprocess(color: vec4f, uv: vec2f) -> vec4f { return color; }']);

    let now = nativeNow.call(performance);
    performance.now = () => now;
    left.write(init + 'left\r\n.anchor\r\nlast\x1b[5;1H');
    right.write(init + 'right');
    const elapsed = [];
    const animation = surface.animateCells({ column: 1, row: { fromCursor: -3 }, columns: 3, rows: 1, intervalMs: 200,
      frame(ms) { elapsed.push(ms); return [ms < 200 ? '\x1b[38;2;255;0;0m###' : '\x1b[38;2;0;255;0m###']; } });
    textures.length = 0;
    assert(ink(draw(left, 'animation starts'), 1, 1, 0), 'the anchored glyphs start red');
    const scratch = targets('create', left).split(',').filter(label => label === 'terminal effect scratch');
    assert(scratch.length > 0, 'an active effect has full-size scratch textures');
    draw(right, 'sibling baseline');

    textures.length = 0;
    const configured = unconfigures;
    surface.suspended = true;
    left.write('left-live');
    right.write(' live' + at(4, 1, green));
    assert(!surface.render() && surface.nextDeadline === null, 'warm suspension stops draws and deadlines');
    pixel(draw(right, 'sibling draws while left is warm'), 4, 1, green, 'sibling live output');
    surface.suspended = false;
    assert(ink(draw(left, 'warm resume'), 1, 1, 0) && elapsed.join() === '0', 'warm resume keeps the active animation frame');
    assert(!textures.length && unconfigures === configured, 'ordinary suspension keeps canvas and targets warm');
    assert(text(left).includes('left-live') && !text(left).includes('right') && text(right).startsWith('right live'), 'shell output remains independent');

    const oldViews = { ...left.views };
    const released = ['host graphics above', 'host graphics below', ...scratch, 'terminal output'].sort().join();
    surface.suspended = true;
    assert(surface.evict(), 'explicit eviction is opt-in');
    assert(unconfigures === configured + 1 && targets('destroy', left) === released, 'eviction discards the canvas and its full-size GPU targets');
    assert(!surface.evict(), 'repeated eviction does not change the residency state');
    textures.length = 0;
    surface.suspended = false;
    assert(ink(draw(left, 'same-size resume without new output'), 1, 1, 0) && elapsed.join() === '0', 'eviction preserves pixels and the animation phase');
    assert(targets('create', left) === released && left.views.below !== oldViews.below && left.views.above !== oldViews.above,
      'same-size resume rebuilds targets and views');

    // No commands encoded against the old views can reach the GPU after reentrant eviction.
    reenter = () => {
      reenter = null;
      surface.suspended = true;
      assert(surface.evict(), 'the callback evicts its own surface');
      surface.suspended = false;
    };
    surface.invalidate();
    const submitted = submissions;
    assert(!surface.render({ time: 1 }) && submissions === submitted, 'reentrant eviction aborts the stale encoder');
    assert(ink(draw(left, 'fresh frame after reentry'), 1, 1, 0), 'a fresh encoder restores the animation');

    surface.suspended = true;
    assert(surface.evict(), 'the pane can evict again');
    left.terminal.resize(18, 5);
    left.write('\r\nwhile hidden');
    now += 250;
    surface.suspended = false;
    assert(ink(draw(left, 'resized resume'), 3, 0, 1) && elapsed.join() === '0,250' && text(left).startsWith('.anchor'),
      'the anchor follows the scrolled line and the animation clock continues through eviction and resize');
    assert(text(left).includes('while hidden') && !text(right).includes('while hidden'), 'hidden output is live and isolated');

    // Drive the same monotonic clock used by WASM instead of sleeping for a DEC timeout.
    left.write(startHold + at(4, 2, red));
    assert(!surface.render({ time: 1 }), 'a hold begins before hiding');
    surface.suspended = true;
    assert(surface.evict(), 'evict a pane with an observed hold');
    right.write(at(4, 1, red));
    pixel(draw(right, 'sibling draws while left is evicted'), 4, 1, red, 'eviction leaves the sibling live');
    now += 400;
    const resumeHeld = label => {
      textures.length = 0;
      surface.suspended = false;
      const submitted = submissions;
      const frames = elapsed.length;
      assert(!surface.render({ time: 1 }) && Math.abs(surface.nextDeadline - 600) < 1
        && submissions === submitted && !targets('create', left) && elapsed.length === frames,
      `${label}: no partial presentation or animation tick, and the original hold deadline remains`);
    };
    resumeHeld('hold entered before hiding');
    left.write(at(5, 2, green) + endHold);
    let sample = draw(left, 'first frame after explicit release');
    pixel(sample, 4, 2, red, 'first half of released frame');
    pixel(sample, 5, 2, green, 'last half of released frame');
    assert(elapsed.join() === '0,250,650', 'the overdue animation resumes with the complete frame');
    animation.dispose();

    surface.suspended = true;
    assert(surface.evict(), 'evict before a hold begins in the hidden pane');
    left.write(startHold + at(4, 2, blue));
    now += 400;
    resumeHeld('hold entered while hidden');
    now += surface.nextDeadline - 1;
    assert(!surface.render({ time: 1 }), 'the previous deadline still holds one millisecond before expiry');
    now += 2;
    sample = draw(left, 'first frame at the original timeout');
    pixel(sample, 4, 2, blue, 'timeout releases buffered output');
    pixel(sample, 5, 2, green, 'timeout preserves existing output');
    assert(surface.nextDeadline === null, 'timeout clears the hold deadline');
    delete performance.now;
    assert(await oldDevice.popErrorScope() === null, 'no stale GPU views or commands on the first device');

    surface.suspended = true;
    assert(surface.evict(), 'evict before pooled device loss');
    const recovered = [left, right].map(({ surface }) => new Promise(resolve => {
      surface.onInvalidate = () => {
        if (!surface.ready || surface.device === oldDevice) return;
        surface.onInvalidate = null;
        resolve(surface.device);
      };
    }));
    oldDevice.destroy();
    let timer;
    const deadline = new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error('evicted pool did not recover')), 10000);
    });
    const [newDevice, siblingDevice] = await Promise.race([Promise.all(recovered), deadline]).finally(() => clearTimeout(timer));
    assert(newDevice === siblingDevice && newDevice !== oldDevice && !surface.render(), 'pool recovers on one device without showing the hidden pane');
    newDevice.pushErrorScope('validation');
    right.write(at(4, 1, blue));
    pixel(draw(right, 'live sibling after loss'), 4, 1, blue, 'the sibling renders on the replacement device');
    surface.suspended = false;
    sample = draw(left, 'evicted pane after loss');
    pixel(sample, 4, 2, blue, 'the evicted pane restores its own completed output');
    pixel(sample, 1, 0, blue, 'the evicted pane restores host pipelines and views');
    assert(await newDevice.popErrorScope() === null, 'recovery uses valid targets on the replacement device');
    assert(errors.length === 0, `surface errors: ${errors.join('\n')}`);
    close(left);
    assert(!surface.evict(), 'a disposed pane cannot evict');
    return 'layer allocations and pixels; warm, evicted, synchronized and recovered panes';
  } finally {
    for (const pane of panes) close(pane);
    delete performance.now;
    GPUDevice.prototype.createTexture = createTexture;
    GPUTexture.prototype.destroy = destroy;
    GPUQueue.prototype.submit = submit;
    GPUCanvasContext.prototype.unconfigure = unconfigure;
  }
}
