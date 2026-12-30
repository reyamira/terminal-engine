// Serialized by the browser harness and run against the public entry point.
export async function checkHostContract() {
  const { createWebGpuHostSurface, WebGpuPool, PAINT_FORMAT, cellToWorkspace, workspaceToCell } = await import('/webgpu.js');
  const assert = (ok, message) => { if (!ok) throw new Error(message); };
  const geometry = { columns: 5, rows: 3, cellWidth: 16, cellHeight: 20, originX: 8, originY: 2,
    width: 96, height: 64, pixelRatio: 1.75 };
  const rect = { left: 12.25, top: -5.5, width: 72, height: 40 };
  const place = { geometry, rect, clip: { left: 20, top: -4.25, width: 25, height: 18.75 } };
  const point = cellToWorkspace(place, 1.25, 1.125);
  assert(point?.x === 33.25 && point.y === 9.8125 && point.visible, 'fractional cells map through non-uniform scale and padding');
  const cell = workspaceToCell(place, point.x, point.y);
  assert(cell?.column === 1.25 && cell.row === 1.125, 'inverse placement preserves fractions');
  assert(workspaceToCell(place, 20, -4.25) !== null && workspaceToCell(place, 45, 9) === null
    && workspaceToCell(place, 35, 14.5) === null, 'clip includes its left and top, but not its right and bottom');
  const unclipped = { geometry, rect };
  assert(workspaceToCell(unclipped, 17.75, 0) === null && workspaceToCell(unclipped, 78.25, 0) === null
    && workspaceToCell(unclipped, 30, 33.25) === null, 'padding and the trailing grid edges have no cell');
  assert(cellToWorkspace(unclipped, -0.25, 0)?.visible === false && cellToWorkspace(place, 3, 0)?.visible === false,
    'forward placement locates out-of-grid and clipped cells without marking them visible');
  assert(cellToWorkspace({ ...place, geometry: { ...geometry, columns: 0 } }, 0, 0) === null
    && workspaceToCell({ ...place, rect: { ...rect, width: 0 } }, 0, 0) === null, 'empty placements have no coordinates');

  const fractionalEdges = {
    geometry: { columns: 1, rows: 1, cellWidth: 10, cellHeight: 10, originX: 10, originY: 10,
      width: 30, height: 30, pixelRatio: 1 },
    rect: { left: 10, top: 10, width: 1, height: 1 },
  };
  const leading = cellToWorkspace(fractionalEdges, 0, 0);
  assert(leading.x === 10 + 1 / 3 && leading.y === 10 + 1 / 3 && leading.visible, 'the padded first cell starts at the exact fractional edge');
  const firstCell = workspaceToCell(fractionalEdges, leading.x, leading.y);
  assert(firstCell?.column === 0 && firstCell.row === 0, 'inverse placement includes the exact top-left edge');
  const trailing = cellToWorkspace(fractionalEdges, 1, 1);
  assert(trailing.x === 10 + 2 / 3 && trailing.y === 10 + 2 / 3 && !trailing.visible
    && workspaceToCell(fractionalEdges, trailing.x, leading.y) === null
    && workspaceToCell(fractionalEdges, leading.x, trailing.y) === null, 'inverse placement excludes the exact right and bottom edges');

  let timer;
  const deadline = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error('standalone host setup or cleanup did not finish')), 12000);
  });
  const bounded = promise => Promise.race([promise, deadline]);
  const pool = new WebGpuPool({ limits: { maxTextureDimension2D: 4096 } });
  const canvas = document.createElement('canvas');
  const pending = Promise.withResolvers();
  const resume = Promise.withResolvers();
  const errors = [];
  const losses = [];
  let draws = 0;
  let wakes = 0;
  let submissions = 0;
  let pipeline;
  let original;
  let host;
  let fresh;
  const { submit } = GPUQueue.prototype;
  GPUQueue.prototype.submit = function (...args) { submissions++; return submit.apply(this, args); };
  try {
    host = await bounded(createWebGpuHostSurface({ canvas, pool,
      onDevice(device) {
        if (original) { pending.resolve(device); return resume.promise; }
        original = device;
        const module = device.createShaderModule({ code: `
          @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
            return vec4f(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
          }
          @fragment fn fs() -> @location(0) vec4f { return vec4f(0.125, 0.0, 0.25, 0.5); }
        ` });
        pipeline = device.createRenderPipeline({ layout: 'auto', vertex: { module }, fragment: { module, targets: [{ format: PAINT_FORMAT }] } });
      },
      onDeviceLost: info => losses.push(info), onError: error => errors.push(error),
      draw({ device, encoder, view, format, geometry: target, time, sample }) {
        draws++;
        assert(device === original && format === PAINT_FORMAT && time === 7.25 && typeof sample === 'function', 'the draw scene uses the requested clock and paint format');
        assert(target.width === 60 && target.height === 36 && target.pixelRatio === 1.5, 'the draw scene uses backing pixels');
        const pass = encoder.beginRenderPass({ colorAttachments: [{ view, loadOp: 'load', storeOp: 'store' }] });
        pass.setPipeline(pipeline);
        pass.setScissorRect(1, 1, 2, 2);
        pass.draw(3);
        pass.end();
      },
    }));
    host.onInvalidate = () => wakes++;
    assert(host.ready && host.device === original && !host.render(), 'a ready host waits for explicit size');
    host.resize(0, 24, 1.5);
    assert(!host.render() && submissions === 0 && draws === 0, 'a zero-area host draws and submits nothing');
    const limit = original.limits.maxTextureDimension2D;
    host.resize(limit * 2, 4, 4);
    assert(host.geometry.width === limit && host.geometry.height === 2 && host.geometry.pixelRatio === 0.5, 'DPR clamps to both GPU dimensions');
    host.resize(40, 24, 1.5);
    assert(host.geometry.width === 60 && host.geometry.height === 36, 'resize sets the backing dimensions');
    assert(host.render({ time: 7.25 }) && draws === 1 && submissions === 1, 'one sized host draw makes one submission');
    const copy = new OffscreenCanvas(canvas.width, canvas.height).getContext('2d');
    copy.drawImage(canvas, 0, 0);
    const pixels = copy.getImageData(0, 0, 4, 4).data;
    const painted = [137, 0, 188, 128];
    assert(pixels.every((value, at) => {
      const pixel = Math.floor(at / 4);
      const x = pixel % 4;
      const y = Math.floor(pixel / 4);
      return Math.abs(value - (x >= 1 && x <= 2 && y >= 1 && y <= 2 ? painted[at % 4] : 0)) <= 3;
    }), 'standalone paint resolves linear premultiplied color over a transparent clear');
    assert(!host.render({ time: 7.25 }), 'an unchanged host does not redraw');
    host.suspended = true;
    const beforeWake = wakes;
    host.invalidate();
    assert(!host.render({ time: 7.25 }), 'a suspended host does not redraw');
    host.suspended = false;
    assert(wakes > beforeWake && draws === 1 && submissions === 1 && host.render({ time: 7.25 }), 'resume wakes the caller without drawing for it');

    document.body.append(canvas);
    const visibleBox = canvas.getBoundingClientRect();
    assert(visibleBox.width === 40 && visibleBox.height === 24, 'the painted host occupies its requested CSS box');
    const beforeCollapse = submissions;
    host.resize(0, 24, 1.5);
    const collapsedBox = canvas.getBoundingClientRect();
    assert(collapsedBox.width * collapsedBox.height === 0 && canvas.width * canvas.height === 0
      && !host.render({ time: 7.25 }) && submissions === beforeCollapse,
    'zero-area resize removes the old CSS area and backing pixels without a submission');
    canvas.remove();

    original.destroy();
    const obsolete = await bounded(pending.promise);
    assert(losses.length === 1 && obsolete !== original && !host.ready && !host.render(), 'automatic recovery waits for replacement device setup');
    host.dispose();
    fresh = await bounded(createWebGpuHostSurface({ canvas: document.createElement('canvas'), pool, draw() {} }));
    assert(fresh.device !== obsolete && (await bounded(obsolete.lost)).reason === 'destroyed', 'disposing during setup releases the last pool lease');
    resume.resolve();
    await bounded(host.recover());
    fresh.resize(6, 6, 1);
    assert(fresh.ready && fresh.render() && errors.length === 0 && losses.length === 1, 'late setup cannot interfere with a new host');
    const device = fresh.device;
    fresh.dispose();
    assert((await bounded(device.lost)).reason === 'destroyed', 'the last host releases its device');
  } finally {
    clearTimeout(timer);
    resume.resolve();
    fresh?.dispose();
    host?.dispose();
    GPUQueue.prototype.submit = submit;
  }
  return 'fractional placement, transparent linear paint, size, idle, suspension and stale device setup';
}
