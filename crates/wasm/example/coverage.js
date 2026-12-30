import { visitRenderedRows } from './fonts.js';

const leases = new WeakMap();

/** The host calls this only inside its synchronous draw callback. */
export function sampleCoverage(lease, pool, device) {
  return leases.get(lease)?.owner?.sample(pool, device) ?? null;
}

/** Owns coverage interest and retains only the mask for the last submitted grid. */
export class Coverage {
  #pool;
  #renderer;
  #wake;
  #report;
  #empty;
  #request;
  #leases = new Set();
  #rows = [];
  #dependencies = new Set();
  #fontSet = null;
  #fontRevision = 0;
  #frame = null;
  #device = null;
  #texture = null;
  #view = null;
  #sample = null;

  constructor({ pool, renderer, wake, report, empty, request }) {
    this.#pool = pool;
    this.#renderer = renderer;
    this.#wake = wake;
    this.#report = report;
    this.#empty = empty;
    this.#request = request;
  }

  acquire({ onChange } = {}) {
    const first = this.#leases.size === 0;
    if (first) this.#renderer.setGlyphCoverage(true);
    const state = { owner: this, onChange, queued: false };
    const lease = Object.freeze({
      get current() { return state.owner?.#frame ?? null; },
      dispose() {
        state.onChange = null;
        state.owner?.#release(state);
      },
    });
    this.#leases.add(state);
    leases.set(lease, state);
    if (this.#frame) this.#notify(state);
    if (first) {
      try { this.#wake(); }
      catch (error) { this.#report(error); }
    }
    return lease;
  }

  #release(state) {
    state.owner = null;
    this.#leases.delete(state);
    if (this.#leases.size) return;
    this.invalidate();
    this.#renderer.setGlyphCoverage(false);
    this.#empty();
  }

  invalidate() {
    this.#fontSet = null;
    this.#resetDependencies();
    this.#device = this.#texture = this.#view = null;
    if (this.#frame) this.#publish(null);
  }

  dispose() {
    this.invalidate();
    for (const state of this.#leases) {
      state.owner = null;
      if (!state.queued) state.onChange = null;
    }
    this.#leases.clear();
    this.#renderer.setGlyphCoverage(false);
  }

  submitted(frame, fontSet, trackFontText) {
    // WASM exposes the mask only for the authoritative grid submission.
    const texture = this.#renderer.glyphCoverage();
    if (!texture) { this.invalidate(); return; }
    const fontSetChanged = this.#fontSet !== fontSet;
    this.#fontSet = fontSet;
    let updatedDependencies = false;
    if (trackFontText) {
      const full = fontSetChanged || !this.#rows.length || this.#rows.length !== frame.geometry.rows ||
        this.#frame?.geometry.columns !== frame.geometry.columns;
      if (full) this.#resetDependencies();
      const text = this.#renderer.renderedText(full);
      if (text.length) {
        this.#updateDependencies(text, fontSet);
        updatedDependencies = true;
      }
    } else if (this.#rows.length) {
      this.#resetDependencies();
    }
    this.#fontRevision = fontSet.installedRevision;
    this.#device = this.#renderer.device;
    if (texture !== this.#texture) {
      this.#texture = texture;
      this.#view = null;
    }
    this.#publish(Object.freeze({ ...frame, fonts: this.#fontStatus() }));
    if (updatedDependencies) this.#requestDependencies();
  }

  fontsChanged(fontSet) {
    if (fontSet !== this.#fontSet || !this.#frame) return;
    const fonts = this.#fontStatus();
    if (fonts !== this.#frame.fonts) this.#publish(Object.freeze({ ...this.#frame, fonts }));
    this.#requestDependencies();
  }

  sample(pool, device) {
    if (pool !== this.#pool) throw new TypeError('Glyph coverage belongs to a different WebGpuPool');
    if (!this.#frame || device !== this.#device) return null;
    this.#view ??= this.#texture.createView({ usage: GPUTextureUsage.TEXTURE_BINDING });
    return this.#sample ??= Object.freeze({ ...this.#frame, view: this.#view });
  }

  #publish(frame) {
    this.#frame = frame;
    this.#sample = null;
    for (const state of this.#leases) this.#notify(state);
  }

  #notify(state) {
    if (!state.onChange || state.queued) return;
    state.queued = true;
    const report = this.#report;
    queueMicrotask(() => {
      state.queued = false;
      const callback = state.onChange;
      if (!state.owner) state.onChange = null;
      try { callback?.(); }
      catch (error) { report(error); }
    });
  }

  #resetDependencies() {
    this.#rows.length = 0;
    this.#dependencies.clear();
  }

  #updateDependencies(text, fontSet) {
    visitRenderedRows(text, (row, start, end) => {
      let dependencies;
      for (let at = start; at < end; at++) dependencies = fontSet.collectDependencies(text[at], dependencies);
      this.#rows[row] = dependencies;
    });
    this.#dependencies.clear();
    for (const row of this.#rows) {
      if (row) for (const entry of row) this.#dependencies.add(entry);
    }
  }

  #fontStatus() {
    return this.#fontSet.coverageStatus(this.#dependencies, this.#fontRevision);
  }

  #requestDependencies() {
    if (this.#dependencies.size) this.#request(this.#fontSet, this.#dependencies);
  }
}
