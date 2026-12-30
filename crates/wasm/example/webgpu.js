import { Coverage } from './coverage.js';
import { FontLoadError, FontSet, JAPANESE_RANGES } from './fonts.js';
import { DeviceLifecycle, PAINT_FORMAT, acquirePool, deviceError, loadWebGpu, poolFor } from './gpu-device.js';

export { FontLoadError, JAPANESE_RANGES, PAINT_FORMAT, loadWebGpu };
export { WebGpuPool, WebGpuUnavailableError } from './gpu-device.js';
export { createHostSurface as createWebGpuHostSurface } from './host-surface.js';
export { cellToWorkspace, workspaceToCell } from './placement.js';

const MAX_COLUMNS = 512;
const MAX_ROWS = 256;
const MAX_CELL = 256;
const DEFAULT_THEME = { selectionBackground: 0x364f73, selectionForeground: null, backgroundOpacity: 1 };

/** Create a terminal that a WebGPU surface can draw. It has the `LiveTerminal` interface. */
export async function createWebGpuTerminal(columns, rows, options = {}) {
  const { LiveTerminal } = await loadWebGpu();
  return LiveTerminal.withOptions(columns, rows, options);
}

class WebGpuSurface {
  #canvas;
  #terminal;
  #renderer;
  #fonts;
  #checkFont;
  #fontRequest = null;
  #options;
  #font;
  #theme;
  #box = null;
  #cell = [1, 1];
  #padding = 0;
  #grid = null;
  #views = null;
  #hosted;
  #graphicsChanged = true;
  #disposed = false;
  #pool;
  #lifecycle;
  #submittedFrame = null;
  /** Counts complete frames. Recovery does not restart it. */
  #submissions = 0;
  /** Exists only while a lease needs glyph coverage. */
  #coverage = null;
  #suspended = false;
  /** GPU targets were discarded and no complete frame has replaced them yet. */
  #evicted = false;
  /** The first frame after eviction waits for synchronized output to finish. */
  #held = false;
  /** Counts evictions, so that a draw can detect one inside a host callback. */
  #evictions = 0;
  #effectRequest = 0;
  #animations = new Map();
  /** Called when a draw is needed for a reason other than terminal output. */
  onInvalidate = null;

  constructor(renderer, fonts, checkFont, options, pool, lease) {
    this.#checkFont = checkFont;
    this.#renderer = renderer;
    this.#fonts = fonts;
    this.#options = options;
    this.#canvas = options.canvas;
    this.#terminal = options.terminal;
    this.#font = { size: 16, ligatures: false, ...options.font };
    this.#theme = { ...DEFAULT_THEME, ...options.theme };
    this.#hosted = Boolean(options.below || options.above);
    this.#pool = pool;
    this.#lifecycle = new DeviceLifecycle(options, pool, lease, {
      lost: () => this.#withdrawFrame(),
      rebind: next => {
        this.#views = null;
        return this.#renderer.recover(next.resources);
      },
      restored: () => this.invalidate(),
    });
  }

  /** The GPUDevice that the engine created. Recovery replaces it. */
  get device() { return this.#renderer.device; }
  /** False between device loss and recovery. Rendering is then a no-op. */
  get ready() { return !this.#disposed && this.#lifecycle.ready; }
  /** Suspend drawing and animation deadlines without changing terminal state. */
  get suspended() { return this.#suspended; }
  set suspended(value) {
    value = Boolean(value);
    if (this.#disposed || value === this.#suspended) return;
    this.#suspended = value;
    this.invalidate();
  }

  /**
   * Experimental. Discard the canvas and full-size GPU targets of a suspended
   * surface. Terminal state, layout, fonts, effects and animations stay.
   */
  evict() {
    if (this.#disposed || !this.#suspended) return false;
    // Repeat the release when already evicted: an interrupted resume can have
    // allocated targets without completing a frame.
    this.#renderer.evict();
    this.#canvas.getContext('webgpu').unconfigure();
    this.#withdrawFrame();
    this.#views = null;
    this.#evictions++;
    const changed = !this.#evicted;
    this.#evicted = true;
    return changed;
  }

  /** Grid placement in canvas pixels, shared by terminal and host graphics. */
  get geometry() {
    const [cellWidth, cellHeight] = this.#cell;
    const columns = this.#grid?.columns ?? 0;
    const rows = this.#grid?.rows ?? 0;
    return { columns, rows, cellWidth, cellHeight, originX: this.#padding, originY: this.#padding,
      width: columns * cellWidth + 2 * this.#padding, height: rows * cellHeight + 2 * this.#padding,
      pixelRatio: this.#box?.pixelRatio ?? 1 };
  }

  /**
   * The last complete terminal frame on the canvas, or null when it shows none.
   * `geometry` above can already describe a later fit.
   */
  get submittedFrame() { return this.#submittedFrame; }

  /** The canvas no longer shows the submitted frame. */
  #withdrawFrame() {
    this.#submittedFrame = null;
    this.#coverage?.invalidate();
  }

  /**
   * Retain a mask of the submitted glyphs for standalone host graphics. Leases
   * share it, and the last one to be disposed releases it.
   */
  acquireGlyphCoverage({ onChange } = {}) {
    if (this.#disposed) throw new Error('The surface is disposed');
    if (onChange !== undefined && typeof onChange !== 'function') throw new TypeError('onChange must be a function');
    this.#coverage ??= new Coverage({
      pool: this.#pool,
      renderer: this.#renderer,
      wake: () => this.onInvalidate?.(),
      report: this.#lifecycle.report,
      empty: () => { this.#coverage = null; },
      request: (fonts, dependencies) => {
        if (fonts === this.#fonts) fonts.requestDependencies(dependencies, ...this.#fontCallbacks(fonts));
      },
    });
    return this.#coverage.acquire({ onChange });
  }

  #visibilityChanged = () => {
    if (!this.#canvas.ownerDocument.hidden) this.onInvalidate?.();
  };

  /**
   * Replace a lost device. This runs by itself after a loss. Call it again to retry
   * after `onError`, for example when the GPU becomes available later.
   */
  recover() { return this.#lifecycle.recover(); }

  #configure() {
    const { pixelRatio } = this.#box;
    const { selectionBackground, selectionForeground, backgroundOpacity } = this.#theme;
    this.#padding = Math.round((this.#options.padding ?? 0) * pixelRatio);
    this.#cell = [...this.#renderer.configure(this.#fonts.primary, this.#font.size * pixelRatio, this.#font.lineHeight,
      this.#padding, this.#font.ligatures, selectionBackground, selectionForeground ?? undefined, backgroundOpacity)];
    // The canvas keeps its frame, but the next mask will not match the old one.
    this.#coverage?.invalidate();
  }

  /**
   * Choose the grid for a CSS box. The caller then resizes the terminal and its
   * backend, as `mountLocalTerminal` does. The canvas covers whole cells only.
   */
  fit(width, height, pixelRatio = globalThis.devicePixelRatio || 1) {
    if (!(width > 0 && height > 0 && pixelRatio > 0)) return null;
    // Very large pages lower the resolution instead of exceeding device limits.
    const limit = this.device.limits.maxTextureDimension2D;
    const ratio = Math.min(pixelRatio, limit / width, limit / height);
    const changed = this.#box?.pixelRatio !== ratio;
    this.#box = { width, height, pixelRatio: ratio, requested: pixelRatio };
    if (changed) this.#configure();
    const [cellWidth, cellHeight] = this.#cell;
    if (cellWidth > MAX_CELL || cellHeight > MAX_CELL) throw new RangeError('The font is too large for terminal cells');
    this.#terminal.setCellSize(cellWidth, cellHeight);
    const count = (pixels, cell, maximum) => Math.max(1, Math.min(maximum, Math.floor((pixels * ratio - 2 * this.#padding) / cell)));
    return { columns: count(width, cellWidth, MAX_COLUMNS), rows: count(height, cellHeight, MAX_ROWS) };
  }

  /** Change size, line height or ligatures. Returns the grid that now fits. */
  setFont(font) {
    this.#font = { ...this.#font, ...font };
    if (!this.#box) return null;
    this.#configure();
    this.invalidate();
    return this.fit(this.#box.width, this.#box.height, this.#box.requested);
  }

  /** Replace the font files. Resolves to the grid that now fits, or null when a later call won. */
  async setFonts(fonts) {
    const next = this.#fontRequest = new FontSet(fonts, this.#checkFont);
    await next.loadRequired(error => { if (this.#fontRequest === next) this.#lifecycle.report(error); });
    if (this.#disposed || this.#fontRequest !== next) return null;
    this.#coverage?.invalidate();
    this.#installFonts(next);
    return this.setFont({});
  }

  /** Try fonts that failed again, for example after the network returns. */
  retryFonts() {
    const fonts = this.#fonts;
    fonts.retry();
    // Fonts without ranges load now. Others load if their characters are visible.
    fonts.requestUnranged(...this.#fontCallbacks(fonts));
    if (this.#coverage) this.#coverage.fontsChanged(fonts);
    // An idle terminal must draw its text again to find the visible characters.
    else if (!this.#disposed && fonts.deferred) this.#renderer.requestFontRefresh();
    this.onInvalidate?.();
  }

  setTheme(theme) {
    this.#theme = { ...this.#theme, ...theme };
    if (this.#box) this.#configure();
    this.invalidate();
  }

  /**
   * Replace the postprocessing chain with trusted WGSL. The previous effects keep
   * drawing until the new ones are ready. Resolves to false when a later call won.
   * Invalid WGSL rejects and keeps the previous effects.
   */
  async setEffects(sources) {
    const request = ++this.#effectRequest;
    if (this.#disposed) return false;
    for (;;) {
      const { device } = this;
      try {
        const installed = await this.#renderer.setEffects(sources);
        if (installed && !this.#disposed) this.onInvalidate?.();
        return installed;
      } catch (error) {
        // A loss is reported in a later task. Compile again on the next device.
        await new Promise(resolve => setTimeout(resolve));
        // Recovery can also have finished by now, so compare devices, not only state.
        if (this.#disposed) return false;
        if (!this.#lifecycle.lost && device === this.device) throw error;
        await this.recover();
        if (request !== this.#effectRequest || this.#disposed) return false;
      }
    }
  }

  set focused(value) {
    this.#renderer.setFocused(value);
    this.onInvalidate?.();
  }

  /** Host graphics changed: call `below` and `above` again on the next render. */
  invalidate() {
    this.#graphicsChanged = true;
    this.onInvalidate?.();
  }

  /** Animate printed ASCII cells without changing the terminal's text. */
  animateCells({ column, row, columns, rows, intervalMs = 50, frame }) {
    if (this.#disposed) throw new Error('The surface is disposed');
    const fromCursor = row !== null && typeof row === 'object';
    const requestedRow = fromCursor ? row.fromCursor : row;
    for (const [name, value, minimum, maximum] of [
      ['column', column, 0, 0xffffffff],
      [fromCursor ? 'row.fromCursor' : 'row', requestedRow, -0x80000000, 0x7fffffff],
      ['columns', columns, 1, 0xffffffff],
      ['rows', rows, 1, 0xffffffff],
    ]) {
      if (!Number.isInteger(value) || value < minimum || value > maximum) {
        throw new RangeError(`${name} must be an integer from ${minimum} to ${maximum}`);
      }
    }
    if (!(intervalMs > 0 && intervalMs <= 0x7fffffff) || !Number.isFinite(intervalMs)) {
      throw new RangeError('intervalMs must be positive and at most 2147483647');
    }
    if (typeof frame !== 'function') throw new TypeError('frame must be a function');
    row = fromCursor ? this.#renderer.liveCursorRow(this.#terminal) + requestedRow : requestedRow;
    if (row < -0x80000000 || row > 0x7fffffff) throw new RangeError('The resolved row must fit a signed 32-bit integer');
    const id = this.#renderer.anchorCells(this.#terminal, column, row, columns, rows);
    const started = performance.now();
    if (!this.#animations.size) this.#canvas.ownerDocument.addEventListener('visibilitychange', this.#visibilityChanged);
    this.#animations.set(id, { frame, rows, maxLineLength: 32 * columns + 16, intervalMs, started, nextFrame: started });
    this.onInvalidate?.();
    return { dispose: () => this.#removeAnimation(id) };
  }

  #removeAnimation(id, invalidate = true) {
    if (!this.#animations.delete(id)) return;
    if (!this.#animations.size) this.#canvas.ownerDocument.removeEventListener('visibilitychange', this.#visibilityChanged);
    this.#renderer.removeCells(id);
    if (invalidate) this.onInvalidate?.();
  }

  #animateCells() {
    if (!this.#animations.size || this.#canvas.ownerDocument.hidden) return;
    const now = performance.now();
    const count = this.#animations.size;
    let visited = 0;
    for (const [id, animation] of this.#animations) {
      // A frame callback can register more animations. Keep this pass bounded.
      if (visited++ === count) break;
      try {
        const visibility = this.#renderer.cellVisibility(this.#terminal, id);
        if (visibility === 0) {
          this.#removeAnimation(id, false);
          continue;
        }
        if (visibility === 1) {
          animation.nextFrame = null;
          continue;
        }
        if (animation.nextFrame !== null && now < animation.nextFrame) continue;
        animation.nextFrame = now + animation.intervalMs;
        const frame = animation.frame;
        const lines = frame(now - animation.started);
        if (!this.ready || this.#suspended) return;
        if (!this.#animations.has(id)) continue;
        if (!Array.isArray(lines) || lines.length !== animation.rows) {
          throw new TypeError(`frame must return an array of exactly ${animation.rows} strings`);
        }
        for (let row = 0; row < animation.rows; row++) {
          if (typeof lines[row] !== 'string') throw new TypeError('Each frame row must be a string');
          if (lines[row].length > animation.maxLineLength) {
            throw new RangeError(`A frame row must not exceed ${animation.maxLineLength} characters including SGR sequences`);
          }
        }
        this.#renderer.setCellFrame(id, lines);
      } catch (error) {
        this.#removeAnimation(id, false);
        this.#lifecycle.report(error);
        if (!this.ready || this.#suspended) return;
      }
    }
  }

  /** The cell under a pointer, clamped to the grid, or null before the first frame. */
  cellAt(clientX, clientY) {
    if (!this.#grid) return null;
    const box = this.#canvas.getBoundingClientRect();
    const { width, height, cellWidth, cellHeight, columns, rows } = this.geometry;
    const x = ((clientX - box.left) * width / box.width - this.#padding) / cellWidth;
    const y = ((clientY - box.top) * height / box.height - this.#padding) / cellHeight;
    const clamp = (value, count) => Math.max(0, Math.min(count - 1, Math.floor(value)));
    return { column: clamp(x, columns), row: clamp(y, rows), outside: y < 0 ? -1 : y >= rows ? 1 : 0 };
  }

  /** A cell's box in CSS pixels relative to the canvas, for overlays and IME. */
  cellBox(column, row) {
    const ratio = this.#box?.pixelRatio ?? 1;
    const [width, height] = this.#cell;
    return { left: (this.#padding + column * width) / ratio, top: (this.#padding + row * height) / ratio,
      width: width / ratio, height: height / ratio };
  }

  /** Milliseconds until a cursor blink or visible cell animation, or null. */
  get nextDeadline() {
    if (!this.ready || this.#suspended) return null;
    let deadline = this.#renderer.nextDeadline() ?? null;
    // Overdue animations cannot run before the held frame is complete.
    if (this.#held || !this.#animations.size || this.#canvas.ownerDocument.hidden) return deadline;
    const now = performance.now();
    for (const { nextFrame } of this.#animations.values()) {
      if (nextFrame === null) continue;
      const wait = Math.max(0, nextFrame - now);
      deadline = deadline === null ? wait : Math.min(deadline, wait);
    }
    return deadline;
  }

  /** Draw if anything changed. `time` is seconds on the application's clock. */
  render({ time = performance.now() / 1000 } = {}) {
    if (!this.ready || this.#suspended || !this.#box) return false;
    if (this.#outputHeld()) return false;
    const evictions = this.#evictions;
    this.#animateCells();
    if (this.#interrupted(evictions)) return false;
    this.#grid = { columns: this.#terminal.columns, rows: this.#terminal.rows };
    if (this.#hosted) this.#drawGraphics(time, evictions);
    // A host callback can also start synchronized output.
    if (this.#interrupted(evictions) || this.#outputHeld()) return false;
    // Record drawn text only while a font could still depend on it. Coverage also
    // reports loading and failed fonts. Host callbacks can change leases.
    const trackFonts = this.#coverage ? this.#fonts.hasMissingFonts : this.#fonts.deferred;
    let drawn = false;
    try { drawn = this.#renderer.render(this.#terminal, time, trackFonts); }
    finally { if (!drawn) this.#checkCanvas(); }
    if (!drawn) return false;
    this.#evicted = false;
    const { geometry } = this;
    const { width, height, pixelRatio } = geometry;
    Object.assign(this.#canvas.style, { width: `${width / pixelRatio}px`, height: `${height / pixelRatio}px` });
    // Synchronized output can present a placeholder, which is not a terminal frame.
    if (this.#renderer.submittedGrid()) {
      this.#submittedFrame = Object.freeze({ revision: ++this.#submissions, geometry: Object.freeze(geometry) });
      if (this.#coverage) this.#coverage.submitted(this.#submittedFrame, this.#fonts, trackFonts);
      else if (trackFonts) this.#fonts.requestRendered(this.#renderer.renderedText(false), ...this.#fontCallbacks(this.#fonts));
    } else this.#withdrawFrame();
    return true;
  }

  /** A draw that fails after it resized the canvas has also cleared it. */
  #checkCanvas() {
    const geometry = this.#submittedFrame?.geometry;
    if (geometry && (geometry.width !== this.#canvas.width || geometry.height !== this.#canvas.height)) this.#withdrawFrame();
  }

  /** An evicted canvas has no earlier frame to show, so it must not start with a partial one. */
  #outputHeld() {
    this.#held = this.#evicted && this.#renderer.outputHeld(this.#terminal);
    return this.#held;
  }

  /** Host callbacks can suspend, evict or dispose the surface that is drawing. */
  #interrupted(evictions) {
    return !this.ready || this.#suspended || evictions !== this.#evictions;
  }

  /** What to do after one font of `fonts` loads or fails. A set that `setFonts` replaced does nothing. */
  #fontCallbacks(fonts) {
    const current = () => !this.#disposed && fonts === this.#fonts;
    return [() => {
      if (!current()) return;
      this.#installFonts(fonts);
      this.onInvalidate?.();
    }, error => {
      if (!current()) return;
      // An `onError` handler can read the failed state and call `retryFonts`.
      this.#coverage?.fontsChanged(fonts);
      this.#lifecycle.report(error);
    }];
  }

  #installFonts(fonts) {
    this.#renderer.setFonts(fonts.files);
    fonts.markInstalled();
    this.#fonts = fonts;
    this.#coverage?.fontsChanged(fonts);
  }

  #drawGraphics(time, evictions) {
    const { below, above } = this.#options;
    const textures = this.#renderer.layers(this.#terminal, Boolean(below), Boolean(above));
    if (textures) {
      this.#views = textures.map(texture => texture?.createView({ format: PAINT_FORMAT }));
      this.#graphicsChanged = true;
    }
    if (!this.#graphicsChanged) return;
    // One host submission carries every layer. The terminal then reuses them.
    const { device, geometry } = this;
    const encoder = device.createCommandEncoder({ label: 'host graphics' });
    for (const [index, draw] of [below, above].entries()) {
      if (!draw) continue;
      const view = this.#views[index];
      encoder.beginRenderPass({ colorAttachments: [{ view, loadOp: 'clear', storeOp: 'store' }] }).end();
      draw({ device, encoder, view, format: PAINT_FORMAT, geometry, time });
      if (this.#interrupted(evictions)) return;
    }
    device.queue.submit([encoder.finish()]);
    this.#renderer.layersChanged();
    this.#graphicsChanged = false;
  }

  /** Release this surface. The last surface in its pool releases the device. */
  dispose() {
    if (this.#disposed) return;
    this.#disposed = true;
    this.onInvalidate = null;
    this.#submittedFrame = null;
    this.#canvas.ownerDocument.removeEventListener('visibilitychange', this.#visibilityChanged);
    for (const id of this.#animations.keys()) this.#renderer.removeCells(id);
    this.#animations.clear();
    this.#coverage?.dispose();
    this.#coverage = null;
    // Rust owns any in-flight rebind. A host's onDevice may never settle.
    this.#renderer.free();
    this.#lifecycle.dispose();
    this.#views = null;
  }
}

/**
 * Draw a terminal from `createWebGpuTerminal` on one canvas, with optional host
 * graphics and effects. The engine creates the GPUDevice; `onDevice` shares it.
 */
export async function createWebGpuSurface(options) {
  const pool = poolFor(options);
  const module = await loadWebGpu();
  if (!(options.terminal instanceof module.LiveTerminal)) {
    throw new TypeError('Create the terminal with createWebGpuTerminal, so that it shares the renderer\'s memory');
  }
  const fonts = new FontSet(options.fonts, module.checkFont);
  await fonts.loadRequired(error => options.onError ? options.onError(error) : console.error(error));
  const lease = await acquirePool(pool);
  let renderer;
  let surface;
  try {
    renderer = lease.resources.createRenderer(options.canvas, fonts.files);
    fonts.markInstalled();
    surface = new WebGpuSurface(renderer, fonts, module.checkFont, options, pool, lease);
  } catch (error) {
    renderer?.free();
    lease.release();
    throw deviceError(error);
  }
  try {
    const { clientWidth, clientHeight } = options.canvas.parentElement ?? options.canvas;
    surface.fit(clientWidth || 640, clientHeight || 384);
    if (options.effects?.length) await surface.setEffects(options.effects);
    await surface.recover();
  } catch (error) {
    surface.dispose();
    throw error;
  }
  return surface;
}
