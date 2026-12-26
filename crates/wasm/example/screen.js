import { FrameReader } from './packed.js';
import { TextMirror } from './text-mirror.js';

const compositionStyle = { width: 'auto', height: 'auto', clipPath: 'none', overflow: 'hidden', fieldSizing: 'content' };
const css = rgb => `#${rgb.toString(16).padStart(6, '0')}`;
const hiddenStyle = { width: '1px', height: '1px', clipPath: 'inset(50%)', overflow: 'hidden', fieldSizing: '' };

/**
 * Browser behavior a canvas lacks: selection, copy, readable text, IME placement
 * and automatic resize. Drawing belongs to the surface, encoding to local.js.
 */
export function bindScreen({ root, viewport, input, terminal, surface, signal, canWrite, resize, schedule }) {
  const window = root.ownerDocument.defaultView;
  const reader = new FrameReader(terminal);
  const mirror = new TextMirror(root.ownerDocument);
  mirror.hide();
  viewport.append(mirror.element);
  const listen = (target, name, handler) => target.addEventListener(name, handler, { signal });
  let state = null;
  let anchor = null;
  let deadline = null;
  let selected = false;

  function select(change) {
    change();
    selected = terminal.selectionText() !== '';
    schedule();
  }
  const clearSelection = () => { if (selected) select(() => terminal.clearSelection()); };
  // Rows are absolute, so output and scrolling do not move a selection.
  const point = event => {
    const cell = surface.cellAt(event.clientX, event.clientY);
    return cell && state && { ...cell, row: cell.row + state.scroll.offset };
  };
  const reportsMouse = event => state?.modes.mouseTracking !== 'none' && !event.shiftKey && canWrite();

  // Mouse events carry the click count. Mouse reporting cancels them at pointerdown.
  listen(viewport, 'mousedown', event => {
    if (event.button !== 0 || reportsMouse(event)) return;
    const cell = point(event);
    if (!cell) return;
    // Keep keyboard focus, and do not select the readable text underneath.
    event.preventDefault();
    if (event.detail === 2) return select(() => terminal.selectWord(cell.column, cell.row));
    if (event.detail >= 3) return select(() => terminal.selectLine(cell.column, cell.row));
    clearSelection();
    anchor = cell;
  });
  listen(window, 'mousemove', event => {
    if (!anchor) return;
    const cell = point(event);
    if (!(event.buttons & 1) || !cell) { anchor = null; return; }
    if (!selected && cell.column === anchor.column && cell.row === anchor.row) return;
    if (cell.outside) terminal.scroll(cell.outside);
    select(() => terminal.select(anchor.column, anchor.row, cell.column, cell.row, event.altKey));
  });
  listen(window, 'mouseup', () => { anchor = null; });
  for (const target of [input, viewport]) listen(target, 'copy', event => {
    const text = selected ? terminal.selectionText() : '';
    if (!text) return;
    event.preventDefault();
    event.clipboardData.setData('text/plain', text);
    clearSelection();
  });

  // The browser draws the composition itself, over the cursor.
  listen(input, 'compositionstart', () => Object.assign(input.style, compositionStyle));
  listen(input, 'compositionend', () => Object.assign(input.style, hiddenStyle));
  listen(input, 'focus', () => { surface.focused = true; });
  listen(input, 'blur', () => {
    surface.focused = false;
    Object.assign(input.style, hiddenStyle);
  });
  surface.focused = root.ownerDocument.activeElement === input;
  surface.onInvalidate = () => {
    if (surface.suspended) clearTimeout(deadline);
    else schedule();
  };

  function placeInput() {
    const box = surface.cellBox(state.cursor.column, state.cursor.row);
    const canvas = viewport.querySelector('[data-terminal-grid]')?.getBoundingClientRect() ?? viewport.getBoundingClientRect();
    const parent = input.offsetParent?.getBoundingClientRect() ?? { left: -window.scrollX, top: -window.scrollY };
    Object.assign(input.style, { margin: '0', left: `${canvas.left - parent.left + box.left}px`,
      top: `${canvas.top - parent.top + box.top}px`, lineHeight: `${box.height}px`, fontSize: `${box.height * 0.8}px` });
  }

  function paint() {
    clearTimeout(deadline);
    if (surface.suspended) return;
    const now = performance.now();
    const image = terminal.tickImages(now);
    reader.read(frame => {
      mirror.update(frame);
      Object.assign(input.style, { color: css(frame.foreground), background: css(frame.background) });
      // The canvas covers whole cells, so the viewport fills the remainder.
      viewport.style.backgroundColor = css(frame.background);
      state = { cursor: frame.cursor, modes: frame.modes, scroll: frame.scroll, rows: frame.rows };
      Object.assign(viewport.dataset, { columns: frame.columns, rows: frame.rows,
        mouseTracking: frame.modes.mouseTracking });
    });
    if (state.cursor.visible) placeInput();
    surface.render();
    // Deadlines, not polls: the next image frame, or the next cursor blink.
    const waits = [image === undefined ? null : image - now, surface.nextDeadline].filter(wait => wait != null);
    if (waits.length) deadline = setTimeout(schedule, Math.max(0, Math.min(...waits)));
  }

  function fit() {
    const { clientWidth, clientHeight } = viewport;
    const grid = surface.fit(clientWidth, clientHeight);
    if (!grid) return;
    // The last painted grid can be several resizes behind while suspended.
    if (!state || grid.columns !== terminal.columns || grid.rows !== terminal.rows) resize(grid.columns, grid.rows);
    // A resized canvas is blank. Draw now, before the browser shows it.
    paint();
  }
  const observer = new window.ResizeObserver(fit);
  observer.observe(viewport);
  // Browser zoom and moving between displays change only the pixel ratio.
  let density;
  function watchDensity() {
    density = window.matchMedia(`(resolution: ${window.devicePixelRatio}dppx)`);
    density.addEventListener('change', () => { fit(); watchDensity(); }, { once: true, signal });
  }
  watchDensity();

  signal.addEventListener('abort', () => {
    observer.disconnect();
    clearTimeout(deadline);
    surface.onInvalidate = null;
  }, { once: true });

  return {
    paint,
    fit,
    clearSelection,
    hasSelection: () => selected,
    /** Positive lines show older output. Returns input for full-screen programs. */
    scroll(lines) {
      const { modes } = state ?? {};
      if (modes?.alternateScreen) {
        if (!modes.alternateScroll) return '';
        const key = lines > 0 ? 'ArrowUp' : 'ArrowDown';
        return terminal.encodeKey(key, key, 'press', 0, 0, '').repeat(Math.min(Math.abs(lines), state.rows));
      }
      terminal.scroll(-lines);
      schedule();
      return '';
    },
    dispose() { mirror.element.remove(); },
  };
}
