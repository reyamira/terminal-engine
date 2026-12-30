// The WebGPU module, pooled devices, and each surface's lease on one device.

/** Host pipelines that draw into a layer must target this format. */
export const PAINT_FORMAT = 'rgba8unorm-srgb';

/** `code` is `unsupported` (no API or insecure page), `no-adapter` or `no-device`. */
export class WebGpuUnavailableError extends Error {
  constructor(code, message, options) {
    super(message, options);
    this.name = 'WebGpuUnavailableError';
    this.code = code;
  }
}

/** Bad fonts and unknown names are caller errors, not missing hardware. */
export function deviceError(error) {
  if (!error?.message?.startsWith('GPU unavailable: ')) return error;
  return new WebGpuUnavailableError('no-device', 'The GPU did not provide the requested device', { cause: error });
}

let engine;
/**
 * Load the WebGPU module. Rejects with `WebGpuUnavailableError` before downloading
 * it when the browser has no usable adapter. `source` overrides the WASM location.
 */
export async function loadWebGpu(source) {
  if (!globalThis.navigator?.gpu) throw new WebGpuUnavailableError('unsupported', 'This browser or page does not provide WebGPU');
  if (!await navigator.gpu.requestAdapter()) throw new WebGpuUnavailableError('no-adapter', 'No compatible GPU is available');
  // Concurrent callers share one instance and its memory. A failed load can be retried.
  engine ??= import('./pkg-webgpu/terminal_engine_webgpu.js').then(async module => {
    await module.default(source === undefined ? undefined : { module_or_path: source });
    return module;
  }).catch(error => { engine = undefined; throw error; });
  return engine;
}

const pools = new WeakMap();

/**
 * Share a device and native GPU/font caches between surfaces. The last surface
 * releases the device. The pool can create another device when used again.
 */
export class WebGpuPool {
  constructor(deviceRequest) {
    pools.set(this, { deviceRequest, current: null });
  }
}

/** The pool that a surface's options select. A surface without one gets a private pool. */
export function poolFor({ pool, deviceRequest }) {
  if (pool !== undefined && deviceRequest !== undefined) {
    throw new TypeError('Set deviceRequest on the pool, not on a pooled surface');
  }
  if (pool === undefined) return new WebGpuPool(deviceRequest);
  if (!pools.has(pool)) throw new TypeError('pool must be a WebGpuPool');
  return pool;
}

function releaseGeneration(state, generation) {
  if (--generation.users) return;
  if (state.current === generation) state.current = null;
  generation.listeners.clear();
  destroyGeneration(generation);
}

function destroyGeneration(generation) {
  generation.resources?.free();
  generation.resources = null;
  generation.device?.destroy();
  generation.device = null;
}

/** Lease the pool's current device, creating it when needed. Call `loadWebGpu` first. */
export async function acquirePool(pool) {
  const state = pools.get(pool);
  for (;;) {
    let generation = state.current;
    if (!generation) {
      generation = { users: 0, resources: null, device: null, lost: null, listeners: new Set() };
      state.current = generation;
      // The caller has loaded the module. Each generation has one resource request.
      generation.pending = engine.then(module => module.WebGpuResources.create(state.deviceRequest)).then(resources => {
        generation.resources = resources;
        generation.device = resources.device;
        if (!generation.users) { destroyGeneration(generation); return; }
        // This promise retains only the generation, not any disposed surface.
        generation.device.lost.then(info => {
          generation.lost = info;
          if (state.current === generation) state.current = null;
          for (const listener of generation.listeners) {
            try { listener(info); } catch (error) { console.error(error); }
          }
          generation.listeners.clear();
        });
      }).catch(error => {
        if (state.current === generation) state.current = null;
        throw deviceError(error);
      });
    }
    generation.users++;
    try { await generation.pending; }
    catch (error) { releaseGeneration(state, generation); throw error; }
    if (generation.lost) { releaseGeneration(state, generation); continue; }
    let released = false;
    return {
      get resources() { return generation.resources; },
      get device() { return generation.device; },
      get lost() { return generation.lost; },
      subscribe(listener) {
        generation.listeners.add(listener);
        if (generation.lost) queueMicrotask(() => {
          if (generation.listeners.has(listener)) listener(generation.lost);
        });
        return () => generation.listeners.delete(listener);
      },
      release() {
        if (released) return;
        released = true;
        releaseGeneration(state, generation);
      },
    };
  }
}

/**
 * One surface's device: host setup, loss, recovery and release. It owns the lease.
 * `options` supplies the public `onDevice`, `onDeviceLost` and `onError` callbacks.
 * The surface supplies `lost()`, `rebind(lease)`, which moves its own GPU state to a
 * replacement device, and `restored()`, called each time drawing can start.
 */
export class DeviceLifecycle {
  #options;
  #pool;
  #lease;
  #surface;
  #unwatch;
  #ready = false;
  #disposed = false;
  #recovery = null;
  #interruptSetup = null;

  constructor(options, pool, lease, surface) {
    this.#options = options;
    this.#pool = pool;
    this.#lease = lease;
    this.#surface = surface;
    this.#watch();
  }

  /** The device is healthy and host setup is complete. */
  get ready() { return this.#ready; }
  get lost() { return this.#lease.lost; }
  get disposed() { return this.#disposed; }

  report = error => {
    if (this.#disposed) return;
    try {
      if (this.#options.onError) this.#options.onError(error);
      else console.error(error);
    } catch (callbackError) { console.error(callbackError); }
  };

  #watch() {
    const lease = this.#lease;
    this.#unwatch = lease.subscribe(({ reason, message }) => {
      if (this.#disposed || lease !== this.#lease) return;
      this.#ready = false;
      this.#surface.lost();
      try { this.#options.onDeviceLost?.({ reason, message }); }
      catch (error) { this.report(error); }
      // The running recovery loop will follow the new generation itself.
      if (this.#interruptSetup) { this.#interruptSetup(); return; }
      if (!this.#disposed) this.recover().then(() => this.recover()).catch(this.report);
    });
  }

  /** Finish host setup, first replacing the device if it was lost. Can be retried. */
  recover() {
    if (this.#disposed || this.#ready) return Promise.resolve();
    this.#recovery ??= Promise.resolve().then(() => this.#prepareDevice()).finally(() => {
      this.#recovery = null;
    });
    return this.#recovery;
  }

  async #prepareDevice() {
    if (this.#disposed) return;
    for (;;) {
      if (this.#lease.lost) {
        const next = await acquirePool(this.#pool);
        if (this.#disposed) { next.release(); return; }
        try { await this.#surface.rebind(next); }
        catch (error) { next.release(); throw deviceError(error); }
        if (this.#disposed) { next.release(); return; }
        this.#unwatch();
        this.#lease.release();
        this.#lease = next;
        this.#watch();
        if (next.lost) continue;
      }
      // A failed host callback affects only this surface. Retry it on the same
      // healthy device instead of destroying a device used by other surfaces.
      if (this.#options.onDevice) {
        // Stop waiting for obsolete host work. Promise.race also observes late
        // rejections without retaining a listener on the shared device.
        const interrupted = new Promise(resolve => { this.#interruptSetup = resolve; });
        try {
          await Promise.race([this.#options.onDevice(this.#lease.device), interrupted]);
        } catch (error) {
          if (!this.#disposed && !this.#lease.lost) throw error;
        } finally {
          this.#interruptSetup = null;
        }
      }
      if (this.#disposed) return;
      if (this.#lease.lost) continue;
      this.#ready = true;
      this.#surface.restored();
      return;
    }
  }

  /** Release the lease. Free every native object on the device first. */
  dispose() {
    if (this.#disposed) return;
    this.#disposed = true;
    this.#ready = false;
    this.#unwatch();
    this.#interruptSetup?.();
    this.#lease.release();
  }
}
