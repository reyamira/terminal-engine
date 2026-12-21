import { FrameReader } from './packed.js';
import { TextMirror } from './text-mirror.js';

function measureFont({ family, size, lineHeight }) {
  const context = new OffscreenCanvas(1, 1).getContext('2d');
  context.font = `${size}px ${family}`;
  const box = context.measureText('M');
  const natural = box.fontBoundingBoxAscent + box.fontBoundingBoxDescent;
  return { cellWidth: Math.max(1, box.width), cellHeight: Math.max(1, Math.ceil(lineHeight ? lineHeight * size : natural)) };
}

/**
 * Plain readable text for browsers without WebGPU. It accepts the same mount and
 * input as the WebGPU surface, but draws no colors, images or application graphics.
 */
export function createTextSurface({ viewport, terminal, font }) {
  const reader = new FrameReader(terminal);
  const mirror = new TextMirror(viewport.ownerDocument);
  const { element } = mirror;
  const face = { family: 'monospace', size: 16, ...font };
  const { cellWidth, cellHeight } = measureFont(face);
  // The mount already provides text for assistive technology.
  element.setAttribute('aria-hidden', 'true');
  element.dataset.terminalGrid = '';
  Object.assign(element.style, { font: `${face.size}px/${cellHeight}px ${face.family}`, width: 'max-content' });
  viewport.append(element);
  return {
    onInvalidate: null,
    focused: false,
    fit(width, height) {
      if (!(width > 0 && height > 0)) return null;
      return { columns: Math.max(1, Math.min(512, Math.floor(width / cellWidth))),
        rows: Math.max(1, Math.min(256, Math.floor(height / cellHeight))) };
    },
    render() { return reader.read(frame => mirror.update(frame)) !== 'none'; },
    // Null leaves selection and copying to the browser.
    cellAt() { return null; },
    cellBox(column, row) {
      return { left: column * cellWidth, top: row * cellHeight, width: cellWidth, height: cellHeight };
    },
    dispose() { element.remove(); },
  };
}
