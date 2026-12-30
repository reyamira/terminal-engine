// Serialized by the browser harness. Canvas readback belongs to the check, not the SDK.
export async function checkCoverageContract(keepEvidence) {
  const { createWebGpuHostSurface, createWebGpuSurface, createWebGpuTerminal, FontLoadError, PAINT_FORMAT, WebGpuPool, cellToWorkspace, workspaceToCell } = await import('/webgpu.js');
  const { mountLocalTerminal } = await import('/local.js');
  const assert = (ok, message) => { if (!ok) throw new Error(message); };
  const readFont = async path => (await fetch(`/fonts/${path}`)).arrayBuffer();
  const latin = await readFont('latin.ttf');
  const japanese = await readFont('japanese.otf');
  const encoder = new TextEncoder();
  const primary = [withRedGlyph(latin)];
  const write = value => terminal.feed(encoder.encode(value));
  const drawPane = message => assert(pane.render({ time: 1 }), `${message}: expected a terminal draw`);
  const same = (a, b) => a.length === b.length && a.every((v, i) => v === b[i]);
  const copy = canvas => {
    const target = document.createElement('canvas');
    target.width = canvas.width;
    target.height = canvas.height;
    const ctx = target.getContext('2d', { willReadFrequently: true });
    ctx.drawImage(canvas, 0, 0);
    return { target, pixels: ctx.getImageData(0, 0, canvas.width, canvas.height) };
  };
  const cell = (image, { originX, originY, cellWidth, cellHeight }, column, row, span = 1, channel = 3) => {
    const x = originX + column * cellWidth;
    const y = originY + row * cellHeight;
    const width = span * cellWidth;
    return Array.from({ length: width * cellHeight }, (_, i) =>
      image.data[((y + Math.floor(i / width)) * image.width + x + i % width) * 4 + channel]);
  };
  const lit = alpha => alpha.some(value => value > 16);
  const empty = alpha => alpha.every(value => value === 0);
  const nextFrame = () => new Promise(resolve => requestAnimationFrame(resolve));
  const turn = async () => { await nextFrame(); await nextFrame(); };
  let stage = 'setup';
  let timer;
  const deadline = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error(`coverage contract deadline: ${stage}`)), 15000);
  });
  const bounded = promise => Promise.race([promise, deadline]);
  const pool = new WebGpuPool();
  const canvas = document.createElement('canvas');
  const hostCanvas = document.createElement('canvas');
  const fontErrors = [];
  const gpuErrors = [];
  const devices = new WeakSet();
  function trackDevice(device) {
    if (devices.has(device)) return;
    devices.add(device);
    device.addEventListener('uncapturederror', ({ error }) => gpuErrors.push(error.message));
  }
  const masks = new Set();
  const destroyed = new Set();
  const maskPipelines = new WeakSet();
  let pipelineCount = 0;
  let maskBinds = 0;
  let submissions = 0;
  const { createTexture, createRenderPipeline } = GPUDevice.prototype;
  const { setPipeline } = GPURenderPassEncoder.prototype;
  const { destroy } = GPUTexture.prototype;
  const { submit } = GPUQueue.prototype;
  GPUDevice.prototype.createTexture = function (descriptor) {
    const texture = createTexture.call(this, descriptor);
    if (descriptor.format === 'r8unorm' && (descriptor.usage & GPUTextureUsage.RENDER_ATTACHMENT)) masks.add(texture);
    return texture;
  };
  GPUDevice.prototype.createRenderPipeline = function (descriptor) {
    const pipeline = createRenderPipeline.call(this, descriptor);
    if (descriptor.fragment?.targets.some(target => target?.format === 'r8unorm')) {
      maskPipelines.add(pipeline);
      pipelineCount++;
    }
    return pipeline;
  };
  GPURenderPassEncoder.prototype.setPipeline = function (pipeline) {
    if (maskPipelines.has(pipeline)) maskBinds++;
    return setPipeline.call(this, pipeline);
  };
  GPUTexture.prototype.destroy = function () {
    if (masks.has(this)) destroyed.add(this);
    return destroy.call(this);
  };
  GPUQueue.prototype.submit = function (...args) { submissions++; return submit.apply(this, args); };

  const fontsStarted = [];
  const fontAttempt = name => {
    const result = Promise.withResolvers();
    const started = Promise.withResolvers();
    return { ...result, started: started.promise, source() {
      fontsStarted.push(name);
      started.resolve();
      return result.promise;
    } };
  };
  const firstFont = fontAttempt('Japanese');
  const retryFont = fontAttempt('Japanese');
  const staleFont = fontAttempt('obsolete');
  let japaneseAttempts = 0;
  const japaneseFont = { ranges: [[0x9b31, 0x9b31]], source: () => (japaneseAttempts++ === 0 ? firstFont : retryFont).source() };
  const stale = { ranges: [[0x23, 0x23], [0x323, 0x323]], source: staleFont.source };
  const vertex = `@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    return vec4f(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
  }`;
  const makePipeline = (device, code) => {
    const module = device.createShaderModule({ code: vertex + code });
    return device.createRenderPipeline({ layout: 'auto', vertex: { module }, fragment: { module, targets: [{ format: PAINT_FORMAT }] } });
  };
  const samplePipeline = (device, channel) => makePipeline(device, `
    @group(0) @binding(0) var source: texture_2d<f32>;
    @fragment fn fs(@builtin(position) point: vec4f) -> @location(0) vec4f {
      let a = textureLoad(source, vec2i(point.xy), 0).${channel};
      return vec4f(a);
    }`);
  const drawQuad = (encoder, view, pipeline, bindings, scissor, clear = false) => {
    const pass = encoder.beginRenderPass({ colorAttachments: [{ view, loadOp: clear ? 'clear' : 'load', storeOp: 'store' }] });
    pass.setPipeline(pipeline);
    if (bindings) pass.setBindGroup(0, bindings);
    if (scissor) pass.setScissorRect(...scissor);
    pass.draw(3);
    pass.end();
  };
  let terminal, pane, host, foreign, session, mounted, mountedTerminal;
  let selected, sampled, sampleOutsideDraw, frozen;
  let saveMask = false;
  let useFrozen = false;
  let cover = false;
  let overlay, maskShader, frozenShader;
  const dims = geometry => [geometry.width, geometry.height, 1];
  const paintSample = (scene, view, source, pipeline, clear) => drawQuad(scene.encoder, view, pipeline,
    scene.device.createBindGroup({ layout: pipeline.getBindGroupLayout(0), entries: [{ binding: 0, resource: source }] }), null, clear);
  const mask = (message, frame = pane.submittedFrame) => {
    host.resize(frame.geometry.width, frame.geometry.height, 1);
    host.invalidate();
    assert(host.render({ time: 1 }), `${message}: expected a host draw`);
    return copy(hostCanvas);
  };
  const notes = [];
  let notify = () => {};
  const nativeNow = performance.now;
  const startHold = '\x1b[?2026h';
  const endHold = '\x1b[?2026l';
  try {
    terminal = await bounded(createWebGpuTerminal(16, 5, { imageBytes: 1 << 20 }));
    pane = await bounded(createWebGpuSurface({ canvas, terminal, pool, fonts: [...primary, japaneseFont, stale], padding: 3,
      font: { size: 22 }, onError: error => fontErrors.push(error),
      onDevice(device) {
        trackDevice(device);
        overlay = makePipeline(device, '@fragment fn fs() -> @location(0) vec4f { return vec4f(0.0, 0.0, 1.0, 1.0); }');
      },
      above({ encoder, view, geometry: { originX, originY, cellWidth, cellHeight } }) {
        if (cover) drawQuad(encoder, view, overlay, null, [originX, originY, cellWidth * 4, cellHeight]);
      },
    }));
    pane.fit(640, 384, 1);
    host = await bounded(createWebGpuHostSurface({ canvas: hostCanvas, pool, onError: error => gpuErrors.push(String(error)),
      onDevice(device) {
        trackDevice(device);
        maskShader = samplePipeline(device, 'r');
        // PAINT_FORMAT quantizes RGB in sRGB. Alpha preserves the original mask bytes.
        frozenShader = samplePipeline(device, 'a');
      },
      draw(scene) {
        sampled = scene.sample(selected);
        if (useFrozen) { paintSample(scene, scene.view, frozen.createView(), frozenShader); return; }
        if (!sampled) return;
        if (saveMask) {
          frozen = scene.device.createTexture({ size: dims(scene.geometry), format: PAINT_FORMAT,
            usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.RENDER_ATTACHMENT });
          paintSample(scene, frozen.createView(), sampled.view, maskShader, true);
        }
        sampleOutsideDraw = scene.sample;
        paintSample(scene, scene.view, sampled.view, maskShader);
      },
    }));
    assert(pane.device === host.device && pane.submittedFrame === null, 'a standalone scene shares the pool and a new pane has no submitted frame');
    const now = nativeNow.call(performance);
    performance.now = () => now;
    write('\x1b[?25l\x1b]11;#000000\x07\x1b]10;#ffffff\x07\x1b[2J\x1b[HWA e\u0301\x1b[2;1HERASE ME\x1b[3;1H┌──┐\x1b[4;1HB');
    drawPane('unleased baseline');
    const baseline = copy(canvas);
    const first = pane.submittedFrame;
    const g = first.geometry;
    assert(Object.isFrozen(first) && Object.isFrozen(g) && g.width === canvas.width && g.height === canvas.height,
      'a submitted frame is an immutable snapshot of the actual canvas');
    const quiet = submissions;
    assert(!pane.render({ time: 1 }) && pane.submittedFrame === first && quiet === submissions
      && masks.size === 0 && pipelineCount === 0 && maskBinds === 0 && fontsStarted.length === 0,
    'an unleased pane allocates no mask, compiles no mask pipeline, and does not submit while idle');

    stage = 'first interest during synchronized output';
    const woke = () => { wakes++; };
    let wakes = 0;
    pane.onInvalidate = woke;
    write(startHold + '\x1b[4;1HF');
    const lease = pane.acquireGlyphCoverage({ onChange() { notes.push(lease.current); notify(lease.current); } });
    selected = lease;
    const canceled = pane.acquireGlyphCoverage({ onChange() { throw new Error('disposed coverage lease notified'); } });
    canceled.dispose();
    assert(wakes > 0 && pane.onInvalidate === woke && lease.current === null && notes.length === 0,
      'first interest wakes the existing caller without publishing or replacing its callback');
    pane.render({ time: 1 });
    assert(pane.submittedFrame === first && lease.current === null && same(copy(canvas).pixels.data, baseline.pixels.data),
      'acquiring during a hold preserves prior pixels and cannot publish partial glyphs');
    write(endHold);
    drawPane('released first interest');
    const fresh = lease.current;
    const complete = copy(canvas);
    const coverage = mask('unoccluded glyphs');
    const originalMask = coverage.pixels;
    assert(sampled?.view instanceof GPUTextureView && sampled.revision === fresh.revision && sampled.geometry === fresh.geometry
      && fresh.revision > first.revision && pane.submittedFrame.revision === fresh.revision && fresh.fonts === 'settled',
    'a released frame can be sampled only through its matching submitted revision');
    assert(notes.length === 0, 'coverage notifications do not run inside render');
    await Promise.resolve();
    assert(notes.length === 1 && notes[0] === fresh, 'first publication notifies once in a microtask');
    assert(masks.size === 1 && pipelineCount > 0 && maskBinds > 0, 'interest creates one retained renderable mask');
    const [maskTexture] = masks;
    assert(maskTexture.usage === (GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING), 'the mask texture has no copy or readback usage');

    let outside;
    try { outside = sampleOutsideDraw(lease); } catch (error) { assert(error instanceof Error, 'out-of-draw sampling reports an error'); }
    assert(!outside && !('texture' in sampled), 'coverage exposes neither out-of-draw sampling nor the raw texture');
    const mono = cell(originalMask, g, 0, 0);
    const presented = cell(complete.pixels, g, 0, 0, 1, 0);
    const decode = value => value <= 10 ? value / 3294.6 : ((value / 255 + 0.055) / 1.055) ** 2.4;
    assert(mono.some(a => a > 8 && a < 240) && mono.every((a, i) => Math.abs(a - decode(presented[i]) * 255) <= 4),
      'monochrome mask matches actual fragment alpha, including contrast and antialiasing');
    const color = cell(originalMask, g, 1, 0);
    const red = cell(complete.pixels, g, 1, 0, 1, 0);
    const green = cell(complete.pixels, g, 1, 0, 1, 1);
    assert(Math.max(...color) >= 108 && Math.max(...color) <= 132 && red.some((value, i) => value > green[i] + 30),
      'a colored glyph contributes its partial palette alpha, not luminance or opaque bounds');
    assert(lit(cell(originalMask, g, 3, 0)), 'a combining cluster contributes ink');
    const line = cell(originalMask, g, 1, 2, 2);
    assert(Array.from({ length: g.cellHeight }, (_, y) => line.slice(y * g.cellWidth * 2, (y + 1) * g.cellWidth * 2))
      .some(scanline => scanline.every(a => a > 240)), 'the procedural box line crosses the cell boundary without gaps');
    assert(empty(cell(originalMask, g, 10, 0)) && originalMask.data[3] === 0, 'blank cells and padding contribute no coverage');

    stage = 'shared leases and retained rows';
    const otherNotes = [];
    const other = pane.acquireGlyphCoverage({ onChange: () => otherNotes.push(other.current) });
    assert(other.current === fresh && otherNotes.length === 0, 'another lease sees the existing frame immediately');
    await Promise.resolve();
    assert(otherNotes.length === 1 && otherNotes[0] === fresh && masks.size === 1, 'an existing publication wakes only the new lease');
    write(startHold + '\x1b[2;1H\x1b[2K');
    pane.render({ time: 1 });
    assert(pane.submittedFrame.revision === fresh.revision && lease.current === fresh
      && same(mask('held erase').pixels.data, originalMask.data), 'held output does not change the published mask');
    performance.now = () => now + 1001;
    drawPane('synchronized timeout');
    delete performance.now;
    const cleared = mask('erased row').pixels;
    assert(lit(cell(originalMask, g, 0, 1)) && empty(cell(cleared, g, 0, 1, g.columns))
      && same(cell(cleared, g, 0, 2, 4), cell(originalMask, g, 0, 2, 4)) && masks.size === 1,
    'a dirty erased row clears while the clean procedural row survives in the same texture');
    write('\x1b[4;3Hsecond');
    drawPane('second draw in one task');
    other.dispose();
    await Promise.resolve();
    assert(notes.length === 2 && notes[1] === lease.current && otherNotes.length === 1 && !destroyed.has(maskTexture),
      'revisions coalesce; disposing a lease cancels a queued callback and preserves other leases');

    stage = 'excluding layers, cursor, backgrounds, decorations and images';
    const beforeOverlay = mask('before overlays').pixels;
    cover = true;
    const greenImage = btoa(String.fromCharCode(0, 255, 0, 255));
    write(`\x1b[5;1H\x1b[4;9;48;2;1;2;3m \x1b[0m\x1b[5;3H\x1b_Ga=T,f=32,s=1,v=1,i=3,c=1,r=1,q=2;${greenImage}\x1b\\\x1b[5;5H\x1b[?25h\x1b[2 q`);
    pane.focused = true;
    pane.invalidate();
    drawPane('visible exclusions');
    const visible = copy(canvas).pixels;
    assert(cell(visible, g, 0, 0, 1, 2).every(v => v > 245) && cell(visible, g, 2, 4, 1, 1).some(v => v > 245)
      && cell(visible, g, 0, 4, 1, 0).some(v => v > 245) && cell(visible, g, 4, 4, 1, 0).every(v => v > 245),
    'the layer, image, decoration and cursor are visible in terminal paint');
    assert(same(mask('pre-occlusion coverage').pixels.data, beforeOverlay.data), 'mask excludes visible graphics and cell decoration');
    await bounded(pane.setEffects(['fn postprocess(c: vec4f, uv: vec2f) -> vec4f { return vec4f(c.a - c.rgb, c.a); }']));
    drawPane('postprocessing');
    assert(cell(copy(canvas).pixels, g, 0, 0, 1, 0).every(v => v > 245)
      && same(mask('before postprocessing').pixels.data, beforeOverlay.data), 'the effect changes presentation but not coverage');
    await bounded(pane.setEffects([]));
    cover = false;
    pane.invalidate();
    write('\x1b[?25l\x1b[5;1H\x1b[2K');

    stage = 'failed Japanese fallback';
    write('\x1b[4;10H鬱');
    drawPane('fallback pixels');
    const fallback = mask('pending Japanese mask').pixels;
    const fallbackRevision = lease.current.revision;
    assert(lease.current.fonts === 'pending', 'the submitted mask reports its visible fallback as pending');
    await bounded(firstFont.started);
    assert(fontsStarted.join() === 'Japanese', 'only the visible Japanese fallback starts loading');
    const failureNotice = Promise.withResolvers();
    notify = frame => { if (frame?.fonts === 'failed') failureNotice.resolve(frame); };
    const beforeFailure = submissions;
    firstFont.reject(new Error('controlled font download failure'));
    const failed = await bounded(failureNotice.promise);
    assert(failed.revision === fallbackRevision && submissions === beforeFailure && fontErrors.length === 1
      && fontErrors[0] instanceof FontLoadError && fontErrors[0].source === japaneseFont.source,
    'failed font state notifies on the old pixels and preserves the surface error');
    stage = 'retrying Japanese fallback';
    pane.retryFonts();
    pane.render({ time: 1 });
    const retryReady = Promise.withResolvers();
    pane.onInvalidate = retryReady.resolve;
    await bounded(retryFont.started);
    retryFont.resolve(japanese);
    await bounded(retryReady.promise);
    assert(lease.current.fonts === 'pending', 'font load completion alone does not settle the mask');
    drawPane('replacement Japanese pixels');
    const settled = mask('settled Japanese mask').pixels;
    const kanji = cell(settled, g, 9, 3, 2);
    assert(lease.current.fonts === 'settled' && lease.current.revision > fallbackRevision && fontsStarted.join() === 'Japanese,Japanese'
      && lit(cell(settled, g, 9, 3)) && lit(cell(settled, g, 10, 3))
      && !same(kanji, cell(fallback, g, 9, 3, 2)), 'retry settles only after the wide Japanese glyph replaces fallback pixels');
    if (keepEvidence) {
      const paneProof = copy(canvas).target;
      const maskProof = mask('visual proof').target;
      for (const [title, image] of [['Terminal paint', paneProof], ['Standalone glyph coverage', maskProof]]) {
        const figure = document.createElement('figure');
        const caption = document.createElement('figcaption');
        caption.textContent = title;
        Object.assign(figure.style, { display: 'inline-block', margin: '16px', color: '#e6eef7', font: '16px sans-serif' });
        Object.assign(image.style, { display: 'block', marginTop: '8px', background: '#162331' });
        figure.append(caption, image);
        document.body.append(figure);
      }
      document.body.style.background = '#0b1017';
    }

    stage = 'visible animation and cluster font dependencies';
    write('\x1b[4;13Hx');
    const animation = pane.animateCells({ column: 12, row: 3, columns: 1, rows: 1, intervalMs: 60000, frame: () => ['#'] });
    drawPane('animated missing font range');
    assert(lease.current.fonts === 'pending', 'font state tracks rendered animation text, not its static cell');
    await bounded(staleFont.started);
    assert(fontsStarted.join() === 'Japanese,Japanese,obsolete', 'the rendered substitution starts its deferred font');
    animation.dispose();
    drawPane('restored static cell');
    assert(lease.current.fonts === 'settled', 'removing the only visible dependency settles without waiting for its load');
    write('\x1b[4;13Hq\u0323');
    drawPane('missing range inside a combined cluster');
    assert(lease.current.fonts === 'pending', 'a combining mark can make a visible cluster pending');
    await bounded(pane.setFonts([...primary, japanese]));
    assert(lease.current === null, 'reconfiguring fonts clears an incompatible sample');
    drawPane('replacement font set');
    const replacement = lease.current;
    await Promise.resolve();
    const beforeObsolete = notes.length;
    staleFont.resolve(japanese);
    await bounded(turn());
    assert(replacement.fonts === 'settled' && lease.current === replacement && notes.length === beforeObsolete && fontErrors.length === 1,
      'a superseded load cannot publish or report an error');

    stage = 'pending resize and eviction';
    const last = pane.submittedFrame;
    const beforeResizeMask = [...masks].at(-1);
    const next = pane.fit(290, 136, 1);
    assert(pane.submittedFrame === last && lease.current === replacement, 'an unapplied fit does not replace submitted placement');
    terminal.resize(next.columns, next.rows);
    drawPane('resized pane');
    const sized = pane.submittedFrame;
    const location = { geometry: sized.geometry, rect: { left: 2.75, top: 3.125, width: sized.geometry.width / 2, height: sized.geometry.height * 1.5 } };
    assert(destroyed.has(beforeResizeMask), 'replacement submission releases the old-size mask');
    const p = cellToWorkspace(location, 1.125, 0.75);
    const c = workspaceToCell(location, p.x, p.y);
    assert(last.geometry.width !== sized.geometry.width && sized.revision > last.revision && p.visible
      && c?.column === 1.125 && c.row === 0.75 && lease.current.revision === sized.revision, 'actual resized geometry drives placement and the mask');
    pane.suspended = true;
    assert(pane.evict() && pane.submittedFrame === null && lease.current === null, 'eviction invalidates both publications');
    assert(empty(mask('evicted pane', sized).pixels.data) && sampled === null, 'a host cannot sample the evicted mask');
    pane.suspended = false;
    drawPane('repopulating evicted glyphs');
    assert(lease.current.revision > sized.revision, 'eviction cannot reset the revision');

    stage = 'foreign pool and shared device loss';
    let foreignSample;
    let rejectedSample;
    foreign = await bounded(createWebGpuHostSurface({ canvas: document.createElement('canvas'), draw(scene) {
      try { foreignSample = scene.sample(lease); } catch (error) { rejectedSample = error; }
    } }));
    foreign.resize(10, 10, 1);
    assert(foreign.render() && (foreignSample === null || rejectedSample instanceof TypeError), 'a host in a foreign pool cannot sample the lease');
    foreign.dispose();
    foreign = null;
    const oldDevice = pane.device;
    const beforeLoss = pane.submittedFrame;
    const ready = surface => new Promise(resolve => {
      surface.onInvalidate = () => { if (surface.ready && surface.device !== oldDevice) resolve(surface.device); };
    });
    const recovered = Promise.all([ready(pane), ready(host)]);
    oldDevice.destroy();
    const [newPaneDevice, newHostDevice] = await bounded(recovered);
    assert(newPaneDevice === newHostDevice && newPaneDevice !== oldDevice && pane.submittedFrame === null && lease.current === null,
      'both surfaces recover on the same replacement device and discard the old sample');
    assert(empty(mask('after loss, before pane draw', beforeLoss).pixels.data) && sampled === null, 'old-generation pixels cannot be sampled');
    drawPane('recovered pane');
    saveMask = true;
    const frozenPixels = mask('freeze in one host draw').pixels;
    saveMask = false;
    assert(lease.current.revision > beforeLoss.revision && frozenPixels.data.some((alpha, i) => i % 4 === 3 && alpha > 16),
      'recovery restores a new revision that the application can freeze in its own texture');
    const latestTexture = [...masks].at(-1);
    const beforeDispose = notes.length;
    lease.dispose();
    assert(lease.current === null && destroyed.has(latestTexture), 'last disposal synchronously destroys the retained mask');
    await Promise.resolve();
    assert(notes.length === beforeDispose, 'disposal cancels pending notifications');
    assert(empty(mask('disposed lease').pixels.data) && sampled === null, 'a disposed lease cannot be sampled');
    useFrozen = true;
    assert(same(mask('private frozen pixels').pixels.data, frozenPixels.data), 'frozen pixels outlive the coverage lease');
    frozen.destroy();
    frozen = null;
    useFrozen = false;
    const work = [masks.size, pipelineCount, maskBinds];
    write('\x1b[1;1Hoff');
    drawPane('unleased redraw');
    assert(same(work, [masks.size, pipelineCount, maskBinds]), 'terminal changes cause no mask work after last disposal');

    stage = 'unleased animation font dependencies';
    const staticFont = fontAttempt('static x');
    const renderedFont = fontAttempt('rendered #');
    await bounded(pane.setFonts([...primary, japanese,
      { ranges: [[0x78, 0x78]], source: staticFont.source },
      { ranges: [[0x23, 0x23]], source: renderedFont.source }]));
    const requests = fontsStarted.length;
    write('\x1b[1;1Hx');
    const unleasedAnimation = pane.animateCells({ column: 0, row: 0, columns: 1, rows: 1,
      intervalMs: 60000, frame: () => ['#'] });
    drawPane('unleased animated glyph');
    await bounded(renderedFont.started);
    assert(fontsStarted.slice(requests).join() === 'rendered #', 'unleased font loading uses the rendered substitution rather than its static cell');
    const installed = Promise.withResolvers();
    pane.onInvalidate = installed.resolve;
    renderedFont.resolve(latin);
    await bounded(installed.promise);
    pane.onInvalidate = null;
    drawPane('unleased fallback replacement');
    assert(same(work, [masks.size, pipelineCount, maskBinds]), 'unleased animation and font replacement perform no mask work');
    unleasedAnimation.dispose();

    stage = 'synthetic blanks and deferred font requests';
    let spaceRequests = 0;
    const spaceFont = { ranges: [[0x20, 0x20]], source() { spaceRequests++; return latin; } };
    await bounded(pane.setFonts([...primary, spaceFont]));
    write('\x1b[2J\x1b[HA\x1b[1;5HB');
    drawPane('unleased text across untouched cells');
    await bounded(turn());
    assert(spaceRequests === 0, 'unleased padding does not request a space-only font');

    const finalLease = pane.acquireGlyphCoverage();
    selected = finalLease;
    drawPane('leased text across untouched cells');
    assert(finalLease.current?.fonts === 'settled', 'synthetic blanks do not make leased coverage pending');
    await bounded(turn());
    assert(spaceRequests === 0, 'leased padding does not request a space-only font');
    const finalMask = [...masks].at(-1);
    pane.dispose();
    assert(finalLease.current === null && pane.submittedFrame === null && destroyed.has(finalMask), 'pane disposal releases even a live coverage lease');
    assert(empty(mask('disposed pane', sized).pixels.data) && sampled === null, 'pane disposal leaves its shared host usable');

    stage = 'idle mounted pane';
    const root = document.createElement('div');
    const viewport = document.createElement('div');
    viewport.style.cssText = 'width: 220px; height: 110px';
    root.append(viewport);
    if (!keepEvidence) document.body.append(root);
    else { root.style.cssText = 'position: absolute; left: -1000px'; document.body.append(root); }
    const mountedCanvas = document.createElement('canvas');
    mountedCanvas.dataset.terminalGrid = '';
    viewport.append(mountedCanvas);
    mountedTerminal = await bounded(createWebGpuTerminal(12, 4));
    mountedTerminal.feed(encoder.encode('\x1b[?25l'));
    mounted = await bounded(createWebGpuSurface({ canvas: mountedCanvas, terminal: mountedTerminal, pool, fonts: [latin] }));
    let ticks = 0;
    session = mountLocalTerminal(root, { viewport, terminal: mountedTerminal, surface: mounted,
      backend: { start() {}, send() {}, resize() {}, dispose() {} }, onFrame: () => ticks++ });
    await bounded(turn());
    const idleFrame = mounted.submittedFrame;
    const mountWake = mounted.onInvalidate;
    const published = Promise.withResolvers();
    const blank = mounted.acquireGlyphCoverage({ onChange: () => published.resolve(blank.current) });
    const blankFrame = await bounded(published.promise);
    selected = blank;
    assert(blankFrame.revision > idleFrame.revision && mounted.onInvalidate === mountWake
      && empty(mask('mounted blank frame', blankFrame).pixels.data) && sampled?.revision === blankFrame.revision,
    'first interest wakes the idle mount and publishes a valid blank frame');
    const idle = [ticks, submissions, maskBinds];
    await bounded(turn());
    assert(same(idle, [ticks, submissions, maskBinds]), 'a leased idle mount does not poll, redraw or submit');
    blank.dispose();
    session.dispose();
    mounted.dispose();
    root.remove();
    await bounded(host.device.queue.onSubmittedWorkDone());
    assert(gpuErrors.length === 0, `WebGPU validation: ${gpuErrors.join('\n')}`);
    const lastDevice = host.device;
    host.dispose();
    assert((await bounded(lastDevice.lost)).reason === 'destroyed', 'the last shared host releases its GPU device');
  } finally {
    clearTimeout(timer);
    delete performance.now;
    session?.dispose();
    mounted?.dispose();
    mountedTerminal?.free();
    frozen?.destroy();
    foreign?.dispose();
    host?.dispose();
    pane?.dispose();
    terminal?.free();
    GPUDevice.prototype.createTexture = createTexture;
    GPUDevice.prototype.createRenderPipeline = createRenderPipeline;
    GPURenderPassEncoder.prototype.setPipeline = setPipeline;
    GPUTexture.prototype.destroy = destroy;
    GPUQueue.prototype.submit = submit;
  }
  return 'submitted frames, retained glyph alpha, synchronized output, font retry, mounted idle and lease cleanup';

  // Add a COLR v0/CPAL paint to the fixture's A outline. The alpha is independent of its RGB.
  function withRedGlyph(font) {
    const source = new DataView(font);
    const text = new TextDecoder();
    const tables = new Map();
    for (let i = 0; i < source.getUint16(4); i++) {
      const at = 12 + 16 * i;
      tables.set(text.decode(new Uint8Array(font, at, 4)), new Uint8Array(font, source.getUint32(at + 8), source.getUint32(at + 12)));
    }
    const cmap = tables.get('cmap');
    const maps = new DataView(cmap.buffer, cmap.byteOffset, cmap.byteLength);
    let glyph = 0;
    for (let i = 0; i < maps.getUint16(2) && !glyph; i++) {
      const map = maps.getUint32(8 + 8 * i);
      if (maps.getUint16(map) !== 4) continue;
      const segments = maps.getUint16(map + 6) / 2;
      for (let j = 0; j < segments; j++) {
        const start = map + 16 + segments * 2 + j * 2;
        if (65 < maps.getUint16(start) || 65 > maps.getUint16(map + 14 + j * 2)) continue;
        const range = start + segments * 4;
        const offset = maps.getUint16(range);
        const index = offset ? maps.getUint16(range + offset + (65 - maps.getUint16(start)) * 2) : 65;
        if (index) glyph = (index + maps.getInt16(start + segments * 2)) & 0xffff;
        break;
      }
    }
    assert(glyph !== 0, 'the baseline font includes A in its BMP cmap');
    const layers = Uint8Array.of(0, 0, 0, 1, 0, 0, 0, 14, 0, 0, 0, 20, 0, 1,
      glyph >> 8, glyph & 255, 0, 0, 0, 1, glyph >> 8, glyph & 255, 0, 0);
    tables.set('COLR', layers);
    tables.set('CPAL', Uint8Array.of(0, 0, 0, 1, 0, 1, 0, 1, 0, 0, 0, 14, 0, 0, 0, 0, 255, 128));
    const head = tables.get('head').slice();
    head.fill(0, 8, 12);
    tables.set('head', head);
    const aligned = n => (n + 3) & ~3;
    let offset = 12 + 16 * tables.size;
    const bytes = new Uint8Array(offset + [...tables.values()].reduce((sum, data) => sum + aligned(data.length), 0));
    const result = new DataView(bytes.buffer);
    const checksum = (start, end) => { let sum = 0; for (let i = start; i < end; i += 4) sum += result.getUint32(i); return sum >>> 0; };
    result.setUint32(0, source.getUint32(0));
    result.setUint16(4, tables.size);
    const selector = Math.floor(Math.log2(tables.size));
    result.setUint16(6, 16 << selector);
    result.setUint16(8, selector);
    result.setUint16(10, 16 * (tables.size - (1 << selector)));
    let at = 12;
    let adjust;
    for (const tag of [...tables.keys()].sort()) {
      const data = tables.get(tag);
      bytes.set(encoder.encode(tag), at);
      bytes.set(data, offset);
      result.setUint32(at + 4, checksum(offset, offset + aligned(data.length)));
      result.setUint32(at + 8, offset);
      result.setUint32(at + 12, data.length);
      if (tag === 'head') adjust = offset + 8;
      offset += aligned(data.length);
      at += 16;
    }
    result.setUint32(adjust, 0xb1b0afba - checksum(0, bytes.length));
    return bytes;
  }
}
