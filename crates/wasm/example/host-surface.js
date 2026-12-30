import { sampleCoverage } from './coverage.js';
import { DeviceLifecycle, PAINT_FORMAT, acquirePool, loadWebGpu, poolFor } from './gpu-device.js';

// The canvas needs premultiplied sRGB bytes, but hosts blend linear premultiplied
// color. This is the conversion in src/graphics/wgpu_renderer/shaders/resolve.wgsl.
const RESOLVE = `
@group(0) @binding(0) var image: texture_2d<f32>;

@vertex fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32((index << 1u) & 2u);
    let y = f32(index & 2u);
    return vec4<f32>(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}

@fragment fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let color = textureLoad(image, vec2<i32>(position.xy), 0);
    if color.a == 0.0 { return vec4<f32>(0.0); }
    let straight = max(color.rgb / color.a, vec3<f32>(0.0));
    let low = straight * 12.92;
    let high = 1.055 * pow(straight, vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055);
    return vec4<f32>(select(high, low, straight <= vec3<f32>(0.0031308)) * color.a, color.a);
}`;

/** Host surfaces on one device share the pipeline. It lives as long as the device. */
const resolvePipelines = new WeakMap();

function resolvePipeline(device, format) {
  let pipeline = resolvePipelines.get(device);
  if (!pipeline) {
    const module = device.createShaderModule({ label: 'standalone host resolve', code: RESOLVE });
    pipeline = device.createRenderPipeline({ label: 'standalone host resolve', layout: 'auto',
      vertex: { module, entryPoint: 'vs_main' }, fragment: { module, entryPoint: 'fs_main', targets: [{ format }] } });
    resolvePipelines.set(device, pipeline);
  }
  return pipeline;
}

const EMPTY = Object.freeze({ width: 0, height: 0, pixelRatio: 1 });

/** Host graphics on their own canvas, without a terminal or fonts. */
class WebGpuHostSurface {
  #canvas;
  #context;
  #draw;
  #pool;
  #device;
  #lifecycle;
  /** The requested CSS size and density, or null before the first `resize`. */
  #box = null;
  /** Replaced by every change of size or density, so that a draw can detect one. */
  #geometry = EMPTY;
  #target = null;
  /** The device that the canvas presents from. */
  #configured = null;
  #changed = true;
  #drawing = false;
  #suspended = false;
  /** Called when a draw is needed. The host schedules `render`. */
  onInvalidate = null;

  constructor(options, pool, lease) {
    this.#canvas = options.canvas;
    this.#context = options.canvas.getContext('webgpu');
    if (!this.#context) throw new Error('The canvas already has a different rendering context');
    this.#draw = options.draw;
    this.#pool = pool;
    this.#device = lease.device;
    this.#lifecycle = new DeviceLifecycle(options, pool, lease, {
      lost: () => {},
      rebind: next => {
        this.#releaseTarget();
        this.#device = next.device;
        // The replacement can have a different size limit.
        this.#layout();
      },
      restored: () => this.invalidate(),
    });
  }

  /** The GPUDevice that the engine created. Recovery replaces it. */
  get device() { return this.#device; }
  /** False between device loss and recovery. Rendering is then a no-op. */
  get ready() { return this.#lifecycle.ready; }
  /** Canvas pixels. Zero before `resize` and for an empty box. */
  get geometry() { return this.#geometry; }

  /** Stop drawing. The canvas keeps its last frame. */
  get suspended() { return this.#suspended; }
  set suspended(value) {
    value = Boolean(value);
    if (this.#lifecycle.disposed || value === this.#suspended) return;
    this.#suspended = value;
    this.invalidate();
  }

  /** Set the CSS size of the canvas. The next `render` applies it with new pixels. An empty size applies now. */
  resize(width, height, pixelRatio = globalThis.devicePixelRatio || 1) {
    if (!(width >= 0 && height >= 0 && pixelRatio > 0) || ![width, height, pixelRatio].every(Number.isFinite)) {
      throw new RangeError('The size must be finite and nonnegative, and pixelRatio must be positive');
    }
    const box = this.#box;
    if (this.#lifecycle.disposed || (box?.width === width && box.height === height && box.pixelRatio === pixelRatio)) return;
    this.#box = { width, height, pixelRatio };
    this.#layout();
    if (!this.#geometry.width) this.#clearCanvas();
    this.invalidate();
  }

  #layout() {
    if (!this.#box) return;
    const { width, height, pixelRatio } = this.#box;
    if (!(width > 0 && height > 0)) {
      this.#geometry = Object.freeze({ width: 0, height: 0, pixelRatio });
      return;
    }
    // Very large pages lower the resolution instead of exceeding device limits.
    const limit = this.#device.limits.maxTextureDimension2D;
    const ratio = Math.min(pixelRatio, limit / width, limit / height);
    const pixels = size => Math.max(1, Math.min(limit, Math.round(size * ratio)));
    this.#geometry = Object.freeze({ width: pixels(width), height: pixels(height), pixelRatio: ratio });
  }

  /** An empty box never draws, so remove the last frame and its textures without GPU commands. */
  #clearCanvas() {
    this.#releaseTarget();
    this.#context.unconfigure();
    this.#configured = null;
    this.#canvas.width = 0;
    this.#canvas.height = 0;
    this.#sizeCanvas();
  }

  #sizeCanvas() {
    Object.assign(this.#canvas.style, { width: `${this.#box.width}px`, height: `${this.#box.height}px` });
  }

  /** Host graphics changed: draw again on the next render. */
  invalidate() {
    this.#changed = true;
    this.onInvalidate?.();
  }

  /** Draw if anything changed. `time` is seconds on the application's clock. */
  render({ time = performance.now() / 1000 } = {}) {
    const geometry = this.#geometry;
    if (!this.ready || this.#suspended || !this.#changed || this.#drawing || !geometry.width) return false;
    const device = this.#device;
    const { view, binding } = this.#prepareTarget();
    const encoder = device.createCommandEncoder({ label: 'standalone host graphics' });
    encoder.beginRenderPass({ colorAttachments: [{ view, loadOp: 'clear', storeOp: 'store' }] }).end();
    // The callback can invalidate again to request the next animation frame.
    this.#changed = false;
    this.#drawing = true;
    let drawing = true;
    let submitted = false;
    try {
      this.#draw({ device, encoder, view, format: PAINT_FORMAT, geometry, time, sample: lease => {
        if (!drawing) throw new Error('Sample glyph coverage only while draw runs');
        return sampleCoverage(lease, this.#pool, device);
      } });
      // The callback can suspend, resize or dispose the surface that is drawing.
      if (!this.ready || this.#suspended || geometry !== this.#geometry) return false;
      this.#present(encoder, binding);
      submitted = true;
      return true;
    } finally {
      drawing = false;
      this.#drawing = false;
      if (!submitted) this.#changed = true;
    }
  }

  #prepareTarget() {
    const { width, height } = this.#geometry;
    if (this.#target?.texture.width === width && this.#target.texture.height === height) return this.#target;
    this.#releaseTarget();
    const device = this.#device;
    const texture = device.createTexture({ label: 'standalone host graphics', size: [width, height], format: PAINT_FORMAT,
      usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING });
    const view = texture.createView();
    const pipeline = resolvePipeline(device, navigator.gpu.getPreferredCanvasFormat());
    const binding = device.createBindGroup({ layout: pipeline.getBindGroupLayout(0), entries: [{ binding: 0, resource: view }] });
    this.#target = { texture, view, binding };
    return this.#target;
  }

  #releaseTarget() {
    this.#target?.texture.destroy();
    this.#target = null;
  }

  #present(encoder, binding) {
    const device = this.#device;
    const canvas = this.#canvas;
    const { width, height } = this.#geometry;
    const format = navigator.gpu.getPreferredCanvasFormat();
    if (this.#configured !== device) {
      this.#context.configure({ device, format, alphaMode: 'premultiplied' });
      this.#configured = device;
    }
    // Resizing clears the canvas, so do it just before the new pixels.
    if (canvas.width !== width) canvas.width = width;
    if (canvas.height !== height) canvas.height = height;
    const pass = encoder.beginRenderPass({ label: 'standalone host resolve', colorAttachments: [{
      view: this.#context.getCurrentTexture().createView(), loadOp: 'clear', storeOp: 'store' }] });
    pass.setPipeline(resolvePipeline(device, format));
    pass.setBindGroup(0, binding);
    pass.draw(3);
    pass.end();
    device.queue.submit([encoder.finish()]);
    this.#sizeCanvas();
  }

  /** Replace a lost device. This runs by itself after a loss. Call it to retry after `onError`. */
  recover() { return this.#lifecycle.recover(); }

  /** Clear the canvas. The last surface in its pool releases the device. */
  dispose() {
    if (this.#lifecycle.disposed) return;
    this.onInvalidate = null;
    this.#releaseTarget();
    this.#context.unconfigure();
    this.#lifecycle.dispose();
  }
}

/** Draw host graphics on one canvas, on a device that terminal surfaces can share. */
export async function createHostSurface(options) {
  if (typeof options.draw !== 'function') throw new TypeError('draw must be a function');
  const pool = poolFor(options);
  await loadWebGpu();
  const lease = await acquirePool(pool);
  let surface;
  try { surface = new WebGpuHostSurface(options, pool, lease); }
  catch (error) { lease.release(); throw error; }
  try { await surface.recover(); }
  catch (error) { surface.dispose(); throw error; }
  return surface;
}
