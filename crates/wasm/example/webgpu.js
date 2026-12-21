import { shaderSource } from './pkg/terminal_engine_wasm.js';
import { AtlasFullError, GlyphAtlas, measureFont } from './glyphs.js';
import { FrameReader, CELL_WORDS, FLAG, cellBackground, cellFlags, cellForeground, cellHasBackground,
  cellHasUnderlineColor, cellSelected, cellText, cellUnderline, cellUnderlineColor, cellWidth } from './packed.js';
import { GRID_SHADER, IMAGE_SHADER } from './webgpu-shaders.js';

const SCENE_FORMAT = 'rgba8unorm';
/** Application pipelines that draw into the scene must target this format. */
export const PAINT_FORMAT = 'rgba8unorm-srgb';
const INSTANCE_BYTES = 20;
const GRID_BYTES = 80;
const EFFECT_BYTES = 64;
const NO_CURSOR = 0xffffffff;
const CURSOR_STYLES = { block: 0, bar: 1, underline: 2, hollow: 3 };
const MAX_COLUMNS = 512;
const MAX_ROWS = 256;
const DEFAULT_FONT = { family: 'monospace', size: 16 };
const DEFAULT_THEME = { cursor: null, selectionBackground: 0x364f73, selectionForeground: null, backgroundOpacity: 1 };

/** `code` is `unsupported` (no API or insecure page), `no-adapter` or `no-device`. */
export class WebGpuUnavailableError extends Error {
  constructor(code, message, options) {
    super(message, options);
    this.name = 'WebGpuUnavailableError';
    this.code = code;
  }
}

async function requestDevice() {
  if (!globalThis.navigator?.gpu) throw new WebGpuUnavailableError('unsupported', 'This browser or page does not provide WebGPU');
  const adapter = await navigator.gpu.requestAdapter();
  if (!adapter) throw new WebGpuUnavailableError('no-adapter', 'No compatible GPU is available');
  try {
    return await adapter.requestDevice({ label: 'terminal' });
  } catch (cause) {
    throw new WebGpuUnavailableError('no-device', 'The GPU did not provide a device', { cause });
  }
}

const toLinear = value => (value /= 255) <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
const linearColor = rgb => [toLinear(rgb >> 16 & 255), toLinear(rgb >> 8 & 255), toLinear(rgb & 255)];
// Vertex colors are little-endian RGBA bytes.
const vertexColor = (rgb, alpha) => ((rgb >> 16 & 255) | (rgb & 0xff00) | (rgb & 255) << 16 | alpha << 24) >>> 0;

/** Everything that dies with one GPUDevice. */
class Gpu {
  constructor(device, canvasFormat) {
    this.device = device;
    this.canvasFormat = canvasFormat;
    const blend = { color: { srcFactor: 'one', dstFactor: 'one-minus-src-alpha' },
      alpha: { srcFactor: 'one', dstFactor: 'one-minus-src-alpha' } };
    const targets = [{ format: PAINT_FORMAT, blend }];
    const primitive = { topology: 'triangle-strip' };
    const gridModule = device.createShaderModule({ label: 'terminal grid', code: GRID_SHADER });
    this.gridLayout = device.createBindGroupLayout({ entries: [
      { binding: 0, visibility: GPUShaderStage.VERTEX | GPUShaderStage.FRAGMENT, buffer: {} },
      { binding: 1, visibility: GPUShaderStage.FRAGMENT, texture: {} }] });
    const layout = device.createPipelineLayout({ bindGroupLayouts: [this.gridLayout] });
    const cells = [{ arrayStride: INSTANCE_BYTES, stepMode: 'instance', attributes: [
      { shaderLocation: 0, offset: 0, format: 'uint16x2' }, { shaderLocation: 1, offset: 4, format: 'unorm8x4' },
      { shaderLocation: 2, offset: 8, format: 'unorm8x4' }, { shaderLocation: 3, offset: 12, format: 'unorm8x4' },
      { shaderLocation: 4, offset: 16, format: 'uint32' }] }];
    const grid = (vertex, fragment, buffers) => device.createRenderPipeline({ label: vertex, layout, primitive,
      vertex: { module: gridModule, entryPoint: vertex, buffers },
      fragment: { module: gridModule, entryPoint: fragment, targets } });
    this.backgrounds = grid('vs_background', 'fs_fill', cells);
    this.glyphs = grid('vs_glyph', 'fs_glyph', cells);
    this.decorations = grid('vs_decoration', 'fs_decoration', cells);
    this.cursor = grid('vs_cursor', 'fs_cursor', cells);
    const imageModule = device.createShaderModule({ label: 'terminal images', code: IMAGE_SHADER });
    this.images = device.createRenderPipeline({ label: 'terminal images', layout: 'auto', primitive,
      vertex: { module: imageModule, entryPoint: 'vs_main', buffers: [{ arrayStride: 32, stepMode: 'instance', attributes: [
        { shaderLocation: 0, offset: 0, format: 'float32x4' }, { shaderLocation: 1, offset: 16, format: 'float32x4' }] }] },
      fragment: { module: imageModule, entryPoint: 'fs_main', targets } });
    this.sampler = device.createSampler({ minFilter: 'linear', magFilter: 'linear' });
    const resolveModule = device.createShaderModule({ label: 'terminal resolve', code: shaderSource('resolve') });
    const resolve = format => device.createRenderPipeline({ label: 'terminal resolve', layout: 'auto',
      vertex: { module: resolveModule, entryPoint: 'vs_main' },
      fragment: { module: resolveModule, entryPoint: 'fs_main', targets: [{ format }] } });
    this.resolveToCanvas = resolve(canvasFormat);
    this.resolveToScene = resolve(SCENE_FORMAT);
    this.gridUniform = device.createBuffer({ size: GRID_BYTES, usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST });
    this.effectUniform = device.createBuffer({ size: EFFECT_BYTES, usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST });
    this.effectLayout = device.createBindGroupLayout({ entries: [
      { binding: 0, visibility: GPUShaderStage.FRAGMENT, texture: {} },
      { binding: 1, visibility: GPUShaderStage.FRAGMENT, sampler: {} },
      { binding: 2, visibility: GPUShaderStage.FRAGMENT, buffer: { minBindingSize: EFFECT_BYTES } }] });
    this.effects = [];
    this.textures = new Map();
    this.targets = [];
  }

  /** Reject invalid WGSL without disturbing the effects already in use. */
  async compileEffects(sources) {
    const { device } = this;
    const layout = device.createPipelineLayout({ bindGroupLayouts: [this.effectLayout] });
    const prelude = shaderSource('effects');
    // Without a scope, the application device would report the error a second time.
    device.pushErrorScope('validation');
    const modules = sources.map((source, index) =>
      device.createShaderModule({ label: `terminal effect ${index}`, code: `${prelude}\n${source}` }));
    const invalid = await device.popErrorScope();
    if (invalid) throw new Error(`Invalid terminal effect: ${invalid.message}`);
    return Promise.all(modules.map((module, index) => {
      // Only the last effect writes to the canvas; earlier ones feed the next.
      const format = index === modules.length - 1 ? this.canvasFormat : SCENE_FORMAT;
      return device.createRenderPipelineAsync({ label: `terminal effect ${index}`, layout,
        vertex: { module, entryPoint: 'vs_main' }, fragment: { module, entryPoint: 'fs_main', targets: [{ format }] } });
    }));
  }

  resizeTargets(width, height) {
    const count = 1 + Math.min(2, this.effects.length);
    if (this.targets.length === count && this.targets[0].width === width && this.targets[0].height === height) return;
    for (const texture of this.targets) texture.destroy();
    this.targets = Array.from({ length: count }, (_, index) => this.device.createTexture({
      label: `terminal target ${index}`, size: [width, height], format: SCENE_FORMAT, viewFormats: [PAINT_FORMAT],
      usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.TEXTURE_BINDING }));
    this.scene = this.targets[0].createView({ format: PAINT_FORMAT });
  }

  destroy() {
    for (const texture of this.targets) texture.destroy();
    for (const { texture } of this.textures.values()) texture.destroy();
    this.atlas?.destroy();
    this.instances?.destroy();
    this.imageInstances?.destroy();
    this.gridUniform.destroy();
    this.effectUniform.destroy();
  }
}

class TerminalSurface {
  #canvas;
  #context;
  #terminal;
  #reader;
  #gpu;
  #ownsDevice;
  #options;
  #font;
  #theme;
  #metrics;
  #box;
  #padding = 0;
  #frame = null;
  #placements = [];
  #scratch = new Uint32Array(0);
  #effectSources = [];
  #time = null;
  #frameCount = 0;
  #focused = true;
  #dirty = true;
  #lost = false;
  #disposed = false;
  /** Called when a draw is needed for a reason other than terminal output. */
  onInvalidate = null;

  constructor(gpu, ownsDevice, options) {
    this.#gpu = gpu;
    this.#ownsDevice = ownsDevice;
    this.#options = options;
    this.#canvas = options.canvas;
    this.#terminal = options.terminal;
    this.#reader = new FrameReader(options.terminal);
    this.#font = { ...DEFAULT_FONT, ...options.font };
    this.#theme = { ...DEFAULT_THEME, ...options.theme };
    this.#context = options.canvas.getContext('webgpu');
    if (!this.#context) throw new WebGpuUnavailableError('unsupported', 'The canvas already uses another rendering context');
    this.#configure();
  }

  get device() { return this.#gpu.device; }
  /** False between losing a device and recovering. Rendering is then a no-op. */
  get ready() { return !this.#lost && !this.#disposed; }

  /** Grid placement in canvas pixels, shared by text, images and application graphics. */
  get geometry() {
    const { cellWidth, cellHeight } = this.#metrics;
    return { columns: this.#frame?.columns ?? 0, rows: this.#frame?.rows ?? 0, cellWidth, cellHeight,
      originX: this.#padding, originY: this.#padding, width: this.#canvas.width, height: this.#canvas.height,
      pixelRatio: this.#box.pixelRatio };
  }

  #configure() {
    this.#context.configure({ device: this.#gpu.device, format: this.#gpu.canvasFormat, alphaMode: 'premultiplied' });
    this.#watch(this.#gpu);
  }

  #watch(gpu) {
    gpu.device.lost.then(async ({ reason, message }) => {
      if (this.#disposed || this.#gpu !== gpu) return;
      this.#lost = true;
      this.#options.onDeviceLost?.({ reason, message, recovering: this.#ownsDevice });
      if (!this.#ownsDevice) return;
      try { await this.recover(); }
      catch (error) { if (!this.#disposed) this.#options.onError?.(error); }
    });
  }

  /**
   * Rebuild after device loss. An application that supplied the device must
   * supply its replacement. The next render redraws everything.
   */
  async recover(device) {
    if (this.#disposed) return;
    if (!device && !this.#ownsDevice) throw new TypeError('Supply a replacement for the application device');
    const next = new Gpu(device ?? await requestDevice(), this.#gpu.canvasFormat);
    let effects;
    try { effects = await next.compileEffects(this.#effectSources); }
    catch (error) { next.destroy(); if (!device) next.device.destroy(); throw error; }
    if (this.#disposed) { next.destroy(); if (!device) next.device.destroy(); return; }
    this.#gpu.destroy();
    this.#gpu = next;
    next.effects = effects;
    this.#lost = false;
    this.#configure();
    this.#rebuildAtlas();
    this.#options.onDevice?.(next.device);
    this.invalidate();
  }

  #rebuildAtlas() {
    this.#gpu.atlas?.destroy();
    this.#gpu.atlas = new GlyphAtlas(this.#gpu.device, this.#font, this.#metrics);
    this.#gpu.gridBinding = null;
    this.#reader.invalidate();
    this.#dirty = true;
  }

  /**
   * Size the canvas for a CSS box and return the grid that fits it. The caller
   * then resizes the terminal and its backend, as `mountLocalTerminal` does.
   */
  fit(width, height, pixelRatio = globalThis.devicePixelRatio || 1) {
    if (!(width > 0 && height > 0 && pixelRatio > 0)) return null;
    // Very large pages lower the resolution instead of exceeding device limits.
    const limit = this.#gpu.device.limits.maxTextureDimension2D;
    const ratio = Math.min(pixelRatio, limit / width, limit / height);
    this.#box = { width, height, pixelRatio: ratio, requested: pixelRatio };
    // Assigning a dimension clears the canvas, even when it is unchanged.
    for (const [name, size] of [['width', width], ['height', height]]) {
      const pixels = Math.max(1, Math.floor(size * ratio));
      if (this.#canvas[name] !== pixels) this.#canvas[name] = pixels;
    }
    this.#canvas.style.width = `${width}px`;
    this.#canvas.style.height = `${height}px`;
    this.#padding = Math.round((this.#options.padding ?? 0) * ratio);
    const metrics = measureFont(this.#font, ratio);
    if (JSON.stringify(metrics) !== JSON.stringify(this.#metrics)) {
      this.#metrics = metrics;
      this.#rebuildAtlas();
    }
    this.#terminal.setCellSize(Math.min(256, metrics.cellWidth), Math.min(256, metrics.cellHeight));
    this.#dirty = true;
    const count = (pixels, cell, maximum) =>
      Math.max(1, Math.min(maximum, Math.floor((pixels - 2 * this.#padding) / cell)));
    return { columns: count(this.#canvas.width, metrics.cellWidth, MAX_COLUMNS),
      rows: count(this.#canvas.height, metrics.cellHeight, MAX_ROWS) };
  }

  /** Change the font, or remeasure it after a web font loads. Returns the new grid. */
  async setFont(font = {}) {
    this.#font = { ...this.#font, ...font };
    await loadFont(this.#font);
    if (this.#disposed) return null;
    this.#metrics = null;
    return this.fit(this.#box.width, this.#box.height, this.#box.requested);
  }

  setTheme(theme) {
    this.#theme = { ...this.#theme, ...theme };
    this.#reader.invalidate();
    this.invalidate();
  }

  /**
   * Replace the postprocessing chain with trusted WGSL. Each source defines
   * `fn postprocess(color: vec4<f32>, uv: vec2<f32>) -> vec4<f32>`, exactly as in
   * the native renderer. Invalid WGSL rejects and keeps the previous chain.
   */
  async setEffects(sources) {
    const gpu = this.#gpu;
    const effects = await gpu.compileEffects(sources);
    this.#effectSources = [...sources];
    // A recovery that ran meanwhile compiled the previous list.
    if (gpu !== this.#gpu) return this.setEffects(sources);
    gpu.effects = effects;
    this.invalidate();
  }

  set focused(value) {
    if (this.#focused === value) return;
    this.#focused = value;
    this.invalidate();
  }

  /** Redraw on the next render, for example when application graphics changed. */
  invalidate() {
    this.#dirty = true;
    this.onInvalidate?.();
  }

  /** The cell under a pointer, clamped to the grid, or null before the first frame. */
  cellAt(clientX, clientY) {
    if (!this.#frame) return null;
    const box = this.#canvas.getBoundingClientRect();
    const { cellWidth, cellHeight } = this.#metrics;
    const x = ((clientX - box.left) * this.#canvas.width / box.width - this.#padding) / cellWidth;
    const y = ((clientY - box.top) * this.#canvas.height / box.height - this.#padding) / cellHeight;
    const clamp = (value, count) => Math.max(0, Math.min(count - 1, Math.floor(value)));
    return { column: clamp(x, this.#frame.columns), row: clamp(y, this.#frame.rows), outside: y < 0 ? -1 : y >= this.#frame.rows ? 1 : 0 };
  }

  /** A cell's box in CSS pixels relative to the canvas, for overlays and IME. */
  cellBox(column, row) {
    const { cellWidth, cellHeight } = this.#metrics;
    const ratio = this.#box.pixelRatio;
    return { left: (this.#padding + column * cellWidth) / ratio, top: (this.#padding + row * cellHeight) / ratio,
      width: cellWidth / ratio, height: cellHeight / ratio };
  }

  /** Draw if anything changed. `time` is seconds on the application's clock. */
  render({ time = performance.now() / 1000 } = {}) {
    if (!this.ready || !this.#box) return false;
    if (!this.#update() && !this.#dirty) return false;
    this.#draw(time);
    this.#dirty = false;
    return true;
  }

  #update() {
    for (let attempt = 0; ; attempt++) {
      try {
        return this.#reader.read(frame => this.#consume(frame)) !== 'none';
      } catch (error) {
        // At most: 1024 to 2048 to 4096, then one clean pass at the largest size.
        if (!(error instanceof AtlasFullError) || attempt === 3) throw error;
        this.#gpu.atlas.reset();
        this.#gpu.gridBinding = null;
        this.#reader.invalidate();
      }
    }
  }

  #consume(frame) {
    const { device } = this.#gpu;
    if (frame.change === 'full') {
      const size = frame.columns * frame.rows * INSTANCE_BYTES;
      if (this.#gpu.instances?.size !== size) {
        this.#gpu.instances?.destroy();
        this.#gpu.instances = device.createBuffer({ label: 'terminal cells', size, usage: GPUBufferUsage.VERTEX | GPUBufferUsage.COPY_DST });
      }
    }
    const rowWords = frame.columns * INSTANCE_BYTES / 4;
    const words = frame.changedRows.length * rowWords;
    if (this.#scratch.length < words) this.#scratch = new Uint32Array(words);
    for (let index = 0; index < frame.changedRows.length; index++) this.#encodeRow(frame, index, index * rowWords);
    // Upload neighboring rows together.
    for (let start = 0; start < frame.changedRows.length;) {
      let end = start + 1;
      while (end < frame.changedRows.length && frame.changedRows[end] === frame.changedRows[end - 1] + 1) end++;
      device.queue.writeBuffer(this.#gpu.instances, frame.changedRows[start] * rowWords * 4,
        this.#scratch, start * rowWords, (end - start) * rowWords);
      start = end;
    }
    this.#frame = { columns: frame.columns, rows: frame.rows, cursor: frame.cursor, foreground: frame.foreground,
      background: frame.background, cellWidth: frame.cellWidth, cellHeight: frame.cellHeight };
    // Last: reading pixels can move WASM memory and detach the arrays above.
    if (frame.placements) this.#updateImages(frame.placements);
  }

  #encodeRow(frame, index, target) {
    const { cells } = frame;
    const { atlas } = this.#gpu;
    const { selectionBackground, selectionForeground } = this.#theme;
    const out = this.#scratch;
    for (let column = 0; column < frame.columns; column++, target += INSTANCE_BYTES / 4) {
      const at = (index * frame.columns + column) * CELL_WORDS;
      const flags = cellFlags(cells, at);
      const span = cellWidth(cells, at);
      let foreground = cellForeground(cells, at);
      let background = cellBackground(cells, at);
      let filled = cellHasBackground(cells, at);
      if (flags & FLAG.inverse) { [foreground, background] = [background, foreground]; filled = true; }
      if (cellSelected(cells, at)) {
        background = selectionBackground;
        foreground = selectionForeground ?? foreground;
        filled = true;
      }
      const alpha = flags & FLAG.faint ? 128 : 255;
      let glyph = 0xffffffff;
      let detail = span | cellUnderline(cells, at) << 3 | (flags & FLAG.strikethrough ? 64 : 0) | (flags & FLAG.overline ? 128 : 0);
      if (span === 0) detail = 0;
      else if (cells[at] !== 0 && cells[at] !== 32 && !(flags & FLAG.invisible)) {
        const text = cellText(frame, at);
        const slot = atlas.slot(cells[at] < 0x80000000 ? cells[at] : text, text,
          (flags & FLAG.bold) !== 0, (flags & FLAG.italic) !== 0, span);
        glyph = (slot.x | slot.y << 16) >>> 0;
        if (slot.color) detail |= 4;
      }
      out[target] = glyph;
      out[target + 1] = vertexColor(foreground, alpha);
      out[target + 2] = filled ? vertexColor(background, 255) : 0;
      out[target + 3] = vertexColor(cellHasUnderlineColor(cells, at) ? cellUnderlineColor(cells, at) : foreground, alpha);
      out[target + 4] = detail;
    }
  }

  #updateImages(placements) {
    const { device, textures, images, sampler } = this.#gpu;
    const limit = device.limits.maxTextureDimension2D;
    const live = new Set();
    this.#placements = [];
    for (const placement of placements) {
      const key = `${placement.imageId}:${placement.generation}`;
      if (!textures.has(key)) {
        const info = this.#terminal.imageInfo(placement.imageId);
        if (!info) continue;
        const [width, height] = info;
        if (width > limit || height > limit) {
          this.#options.onError?.(new Error(`Image ${placement.imageId} exceeds the GPU limit of ${limit} pixels`));
          continue;
        }
        const pixels = this.#terminal.imagePixels(placement.imageId);
        if (!pixels) continue;
        const texture = device.createTexture({ label: 'terminal image', size: [width, height], format: PAINT_FORMAT,
          usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST });
        device.queue.writeTexture({ texture }, pixels, { bytesPerRow: width * 4 }, [width, height]);
        textures.set(key, { texture, binding: device.createBindGroup({ layout: images.getBindGroupLayout(0),
          entries: [{ binding: 0, resource: texture.createView() }, { binding: 1, resource: sampler }] }) });
      }
      live.add(key);
      this.#placements.push({ ...placement, key });
    }
    for (const [key, { texture }] of textures) if (!live.has(key)) { texture.destroy(); textures.delete(key); }
  }

  #writeUniforms(time) {
    const { device, gridUniform, effectUniform, effects } = this.#gpu;
    const { cellWidth, cellHeight, line, underline } = this.#metrics;
    const { columns, rows, cursor, foreground, background } = this.#frame;
    const { width, height } = this.#canvas;
    const data = new ArrayBuffer(GRID_BYTES);
    const floats = new Float32Array(data);
    const integers = new Uint32Array(data);
    const column = cursor.column - (cursor.wideTail ? 1 : 0);
    const style = this.#focused ? CURSOR_STYLES[cursor.style] : CURSOR_STYLES.hollow;
    floats.set([width, height, this.#padding, this.#padding, cellWidth, cellHeight]);
    integers.set([columns, cursor.visible ? cursor.row * columns + column : NO_CURSOR], 6);
    floats.set([...linearColor(this.#theme.cursor ?? cursor.color ?? foreground), 1, ...linearColor(background), 1], 8);
    integers[16] = style;
    floats.set([line, underline], 17);
    device.queue.writeBuffer(gridUniform, 0, data);
    if (effects.length) {
      // The layout is EffectUniforms in the shared effects.wgsl.
      const effect = new ArrayBuffer(EFFECT_BYTES);
      const elapsed = this.#time === null ? 0 : Math.max(0, time - this.#time);
      new Float32Array(effect).set([width, height, time, 0, this.#padding, this.#padding,
        columns * cellWidth, rows * cellHeight, cellWidth, cellHeight, 0, 0, elapsed]);
      const words = new Uint32Array(effect);
      words[3] = this.#frameCount++;
      words.set([columns, rows], 10);
      words[13] = this.#focused ? 1 : 0;
      device.queue.writeBuffer(effectUniform, 0, effect);
      this.#time = time;
    } else this.#time = null;
    return cursor.visible ? style : null;
  }

  #writeImages() {
    if (!this.#placements.length) return;
    const { device } = this.#gpu;
    const { cellWidth, cellHeight } = this.#metrics;
    const { width, height } = this.#canvas;
    // The VT sizes images from its own cell size; follow this surface's cells.
    const scaleX = cellWidth / (this.#frame.cellWidth || cellWidth);
    const scaleY = cellHeight / (this.#frame.cellHeight || cellHeight);
    const data = new Float32Array(this.#placements.length * 8);
    this.#placements.forEach((image, index) => data.set([
      (this.#padding + image.column * cellWidth + image.offsetX * scaleX) / width * 2 - 1,
      1 - (this.#padding + image.row * cellHeight + image.offsetY * scaleY) / height * 2,
      image.width * scaleX / width * 2, -image.height * scaleY / height * 2,
      image.sourceX, image.sourceY, image.sourceWidth, image.sourceHeight], index * 8));
    if (!this.#gpu.imageInstances || this.#gpu.imageInstances.size < data.byteLength) {
      this.#gpu.imageInstances?.destroy();
      this.#gpu.imageInstances = device.createBuffer({ size: data.byteLength * 2, usage: GPUBufferUsage.VERTEX | GPUBufferUsage.COPY_DST });
    }
    device.queue.writeBuffer(this.#gpu.imageInstances, 0, data);
  }

  #draw(time) {
    const gpu = this.#gpu;
    const { device } = gpu;
    const { width, height } = this.#canvas;
    gpu.resizeTargets(width, height);
    const cursorStyle = this.#writeUniforms(time);
    this.#writeImages();
    gpu.gridBinding ??= device.createBindGroup({ layout: gpu.gridLayout, entries: [
      { binding: 0, resource: { buffer: gpu.gridUniform } }, { binding: 1, resource: gpu.atlas.texture.createView() }] });
    const encoder = device.createCommandEncoder({ label: 'terminal frame' });
    const opacity = this.#theme.backgroundOpacity;
    const [r, g, b] = linearColor(this.#frame.background).map(value => value * opacity);
    const view = gpu.scene;
    const { below, above } = this.#options;
    const scene = { encoder, view, format: PAINT_FORMAT, geometry: this.geometry, time };
    encoder.beginRenderPass({ colorAttachments: [{ view, loadOp: 'clear', storeOp: 'store', clearValue: [r, g, b, opacity] }] }).end();
    below?.(scene);
    this.#drawGrid(encoder, view, cursorStyle);
    above?.(scene);
    this.#present(encoder);
    device.queue.submit([encoder.finish()]);
  }

  #drawGrid(encoder, view, cursorStyle) {
    const gpu = this.#gpu;
    const { columns, rows } = this.#frame;
    const { cellWidth, cellHeight } = this.#metrics;
    const { width, height } = this.#canvas;
    const right = Math.min(width, this.#padding + columns * cellWidth);
    const bottom = Math.min(height, this.#padding + rows * cellHeight);
    // During a resize the previous grid can briefly lie outside a smaller canvas.
    if (right <= this.#padding || bottom <= this.#padding) return;
    const pass = encoder.beginRenderPass({ colorAttachments: [{ view, loadOp: 'load', storeOp: 'store' }] });
    pass.setScissorRect(this.#padding, this.#padding, right - this.#padding, bottom - this.#padding);
    const cells = pipeline => {
      pass.setPipeline(pipeline);
      pass.setBindGroup(0, gpu.gridBinding);
      pass.setVertexBuffer(0, gpu.instances);
      pass.draw(4, columns * rows);
    };
    const cursor = () => {
      const { column, row, wideTail } = this.#frame.cursor;
      pass.setPipeline(gpu.cursor);
      pass.setBindGroup(0, gpu.gridBinding);
      pass.setVertexBuffer(0, gpu.instances);
      pass.draw(4, 1, 0, row * columns + column - (wideTail ? 1 : 0));
    };
    const images = layer => this.#placements.forEach((image, index) => {
      if (image.layer !== layer) return;
      pass.setPipeline(gpu.images);
      pass.setBindGroup(0, gpu.textures.get(image.key).binding);
      pass.setVertexBuffer(0, gpu.imageInstances);
      pass.draw(4, 1, 0, index);
    });
    images('belowBackground');
    cells(gpu.backgrounds);
    images('belowText');
    if (cursorStyle === CURSOR_STYLES.block) cursor();
    cells(gpu.glyphs);
    cells(gpu.decorations);
    images('aboveText');
    if (cursorStyle !== null && cursorStyle !== CURSOR_STYLES.block) cursor();
    pass.end();
  }

  #present(encoder) {
    const gpu = this.#gpu;
    const { device, effects, targets } = gpu;
    const canvas = this.#context.getCurrentTexture().createView();
    const pass = (view, pipeline, entries, layout) => {
      const pass = encoder.beginRenderPass({ colorAttachments: [{ view, loadOp: 'clear', storeOp: 'store' }] });
      pass.setPipeline(pipeline);
      pass.setBindGroup(0, device.createBindGroup({ layout, entries }));
      pass.draw(3);
      pass.end();
    };
    const resolve = effects.length ? gpu.resolveToScene : gpu.resolveToCanvas;
    pass(effects.length ? targets[1].createView() : canvas, resolve,
      [{ binding: 0, resource: gpu.scene }], resolve.getBindGroupLayout(0));
    // Alternate between the two spare targets: 1, 2, 1, ... then the canvas.
    const spare = index => targets[1 + index % 2];
    effects.forEach((pipeline, index) => {
      const output = index === effects.length - 1 ? canvas : spare(index + 1).createView();
      pass(output, pipeline, [{ binding: 0, resource: spare(index).createView() }, { binding: 1, resource: gpu.sampler },
        { binding: 2, resource: { buffer: gpu.effectUniform } }], gpu.effectLayout);
    });
  }

  /** Release GPU resources. An application-owned device stays open. */
  dispose() {
    if (this.#disposed) return;
    this.#disposed = true;
    this.#context.unconfigure();
    this.#gpu.destroy();
    if (this.#ownsDevice) this.#gpu.device.destroy();
  }
}

async function loadFont(font) {
  // System fonts resolve at once. A failed web font leaves the browser's fallback.
  await globalThis.document?.fonts?.load(`${font.size}px ${font.family}`).catch(() => {});
}

/**
 * Create one canvas for terminal text, images, application graphics and effects.
 * Rejects with `WebGpuUnavailableError` before touching the canvas, so the
 * application can use the same element with another renderer.
 */
export async function createWebGpuSurface(options) {
  const device = options.device ?? await requestDevice();
  let gpu;
  let surface;
  try {
    gpu = new Gpu(device, options.format ?? navigator.gpu.getPreferredCanvasFormat());
    await loadFont({ ...DEFAULT_FONT, ...options.font });
    surface = new TerminalSurface(gpu, !options.device, options);
    await surface.setEffects(options.effects ?? []);
  } catch (error) {
    if (surface) surface.dispose();
    else { gpu?.destroy(); if (!options.device) device.destroy(); }
    throw error;
  }
  const { clientWidth, clientHeight } = options.canvas;
  surface.fit(clientWidth || 640, clientHeight || 384);
  options.onDevice?.(device);
  return surface;
}
