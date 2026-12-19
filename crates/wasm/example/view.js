import { LiveTerminal } from './pkg/terminal_engine_wasm.js';
import { boundedCanvasSize, createGraphics } from './graphics.js';

const encoder = new TextEncoder();
const reset = encoder.encode('\u001bc');
const chunkBytes = 64 * 1024;
const color = rgb => `rgb(${rgb.join(',')})`;

function foreground(cell) {
  return color(cell.flags & 16 ? cell.background : cell.foreground);
}

function background(cell) {
  if (cell.flags & 16) return color(cell.foreground);
  return cell.explicit_background ? color(cell.background) : null;
}

function rowKey(row) {
  return JSON.stringify(row);
}

function textRow(document, cells) {
  const fragment = document.createDocumentFragment();
  let run;
  let content = '';
  let runKey;
  let columns = 0;
  const finish = () => {
    if (!run) return;
    run.textContent = content;
    run.style.width = `calc(var(--terminal-cell-width) * ${columns})`;
    fragment.append(run);
  };
  for (const cell of cells) {
    if (!cell.width) continue;
    const key = `${foreground(cell)}:${cell.flags & ~16}`;
    if (key !== runKey) {
      finish();
      run = document.createElement('span');
      run.className = 'terminal-run';
      run.style.color = foreground(cell);
      run.style.fontWeight = cell.flags & 1 ? 'bold' : 'normal';
      run.style.fontStyle = cell.flags & 2 ? 'italic' : 'normal';
      if (cell.flags & 4) run.style.opacity = '0.5';
      const decorations = [];
      if ((cell.flags >> 8) & 7) decorations.push('underline');
      if (cell.flags & 64) decorations.push('line-through');
      if (cell.flags & 128) decorations.push('overline');
      run.style.textDecorationLine = decorations.join(' ') || 'none';
      const underline = (cell.flags >> 8) & 7;
      run.style.textDecorationStyle = ['solid', 'solid', 'double', 'wavy', 'dotted', 'dashed'][underline] || 'solid';
      runKey = key;
      columns = 0;
      content = '';
    }
    columns += cell.width;
    content += cell.flags & 32 ? ' '.repeat(cell.width) : cell.text || ' ';
  }
  finish();
  return fragment;
}

/** Render independent ANSI viewport snapshots; scrollback remains on the host. */
export function createView({ terminal, signal, limits }) {
  const document = terminal.ownerDocument;
  const window = document.defaultView;
  const grid = document.createElement('div');
  grid.className = 'terminal-grid';
  grid.dataset.terminalGrid = '';
  const backgroundCanvas = document.createElement('canvas');
  backgroundCanvas.className = 'terminal-background';
  backgroundCanvas.dataset.terminalBackground = '';
  backgroundCanvas.setAttribute('aria-hidden', 'true');
  const text = document.createElement('div');
  text.className = 'terminal-text';
  const cursor = document.createElement('div');
  cursor.className = 'terminal-cursor';
  cursor.dataset.terminalCursor = '';
  cursor.setAttribute('aria-hidden', 'true');
  cursor.hidden = true;
  const measure = document.createElement('span');
  measure.className = 'terminal-measure';
  measure.textContent = 'M';
  measure.setAttribute('aria-hidden', 'true');
  grid.append(backgroundCanvas, text, cursor, measure);
  terminal.append(grid);
  const graphics = createGraphics({ terminal: grid, signal, limits });
  const context = backgroundCanvas.getContext('2d');
  if (!context) {
    graphics.dispose();
    grid.remove();
    throw new Error('The browser cannot draw terminal backgrounds.');
  }
  let vt;
  let dimensions;
  let previousAnsi;
  let frame;
  let keys = [];
  let currentKeys = [];
  let rowElements = [];
  let cellWidth = 0;
  let cellHeight = 0;
  let pixelRatio = 0;
  let disposed = false;

  function draw() {
    if (!frame || disposed) return;
    const bounds = measure.getBoundingClientRect();
    const nextWidth = bounds.width;
    const nextHeight = bounds.height;
    if (!nextWidth || !nextHeight) return;
    const ratio = window.devicePixelRatio || 1;
    const geometryChanged = nextWidth !== cellWidth || nextHeight !== cellHeight || ratio !== pixelRatio;
    cellWidth = nextWidth;
    cellHeight = nextHeight;
    pixelRatio = ratio;
    terminal.style.setProperty('--terminal-cell-width', `${cellWidth}px`);
    terminal.style.setProperty('--terminal-cell-height', `${cellHeight}px`);
    grid.style.width = `${frame.columns * cellWidth}px`;
    grid.style.height = `${frame.rows * cellHeight}px`;
    grid.style.backgroundColor = color(frame.default_background);
    const { width, height } = boundedCanvasSize(frame.columns * cellWidth * ratio, frame.rows * cellHeight * ratio, limits);
    const resized = backgroundCanvas.width !== width || backgroundCanvas.height !== height;
    if (resized) {
      backgroundCanvas.width = width;
      backgroundCanvas.height = height;
    }
    context.setTransform(width / (frame.columns * cellWidth), 0, 0, height / (frame.rows * cellHeight), 0, 0);
    for (let y = 0; y < frame.rows; y++) {
      const cells = frame.cells[y];
      const key = currentKeys[y];
      const changed = keys[y] !== key;
      if (changed) {
        if (!rowElements[y]) {
          rowElements[y] = document.createElement('div');
          rowElements[y].className = 'terminal-row';
          text.append(rowElements[y]);
        }
        rowElements[y].replaceChildren(textRow(document, cells));
        keys[y] = key;
      }
      if (!changed && !geometryChanged && !resized) continue;
      // Include spacer-cell backgrounds; they can differ from the wide glyph's cell.
      for (let x = 0; x < cells.length;) {
        const fill = background(cells[x]);
        let end = x + 1;
        while (end < cells.length && background(cells[end]) === fill) end++;
        if (fill === null) {
          context.clearRect(x * cellWidth, y * cellHeight, (end - x) * cellWidth, cellHeight);
        } else {
          context.fillStyle = fill;
          context.fillRect(x * cellWidth, y * cellHeight, (end - x) * cellWidth, cellHeight);
        }
        x = end;
      }
    }
    while (rowElements.length > frame.rows) rowElements.pop().remove();
    keys.length = frame.rows;
    cursor.hidden = !frame.cursor;
    if (frame.cursor) {
      cursor.style.left = `${frame.cursor[0] * cellWidth}px`;
      cursor.style.top = `${frame.cursor[1] * cellHeight}px`;
    }
    return graphics.render(frame.images || [], { columns: frame.columns, rows: frame.rows, cellWidth, cellHeight });
  }

  const observer = new ResizeObserver(() => { draw(); });
  observer.observe(measure);
  // Font loading can change the monospace metrics without a new host frame.
  const fontsChanged = () => { draw(); };
  document.fonts?.addEventListener('loadingdone', fontsChanged);
  window.addEventListener('resize', fontsChanged);

  function dispose() {
    if (disposed) return;
    disposed = true;
    observer.disconnect();
    document.fonts?.removeEventListener('loadingdone', fontsChanged);
    window.removeEventListener('resize', fontsChanged);
    signal?.removeEventListener('abort', dispose);
    graphics.dispose();
    vt?.free();
    vt = undefined;
    frame = undefined;
    rowElements = [];
    keys = [];
    currentKeys = [];
    grid.remove();
    for (const name of ['columns', 'rows', 'mouseTracking', 'mouseSgr', 'bracketedPaste', 'scrollbackAllowed']) {
      delete terminal.dataset[name];
    }
    terminal.style.removeProperty('--terminal-cell-width');
    terminal.style.removeProperty('--terminal-cell-height');
  }

  signal?.addEventListener('abort', dispose, { once: true });
  if (signal?.aborted) dispose();

  return {
    render(message) {
      if (disposed) return;
      const nextDimensions = `${message.columns}x${message.rows}`;
      if (dimensions !== nextDimensions) {
        if (vt) vt.resize(message.columns, message.rows);
        else vt = new LiveTerminal(message.columns, message.rows);
        dimensions = nextDimensions;
        previousAnsi = undefined;
      }
      if (previousAnsi !== message.ansi) {
        // A frame is a snapshot, not a continuation of the preceding VT stream.
        vt.feed(reset);
        const bytes = encoder.encode(message.ansi);
        for (let start = 0; start < bytes.length; start += chunkBytes) {
          vt.feed(bytes.subarray(start, start + chunkBytes));
        }
        frame = JSON.parse(vt.frame());
        currentKeys = frame.cells.map(rowKey);
        previousAnsi = message.ansi;
      }
      frame.images = message.images || [];
      terminal.dataset.columns = String(message.columns);
      terminal.dataset.rows = String(message.rows);
      terminal.dataset.mouseTracking = message.mouseTracking || 'none';
      terminal.dataset.mouseSgr = String(Boolean(message.mouseSgr));
      terminal.dataset.bracketedPaste = String(Boolean(message.bracketedPaste));
      terminal.dataset.scrollbackAllowed = String(Boolean(message.scrollbackAllowed));
      return draw();
    },
    dispose,
  };
}
