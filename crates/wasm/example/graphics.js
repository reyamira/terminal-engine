const DEFAULT_LIMITS = {
  graphicsInlineBytes: 8 * 1024 * 1024,
  maxImageEdge: 2048,
  maxGraphicsPlacements: 128,
  maxViewportPixels: 4 * 1024 * 1024,
};
const layers = ['belowBackground', 'belowText', 'aboveText'];

function integer(value, minimum, maximum) {
  return Number.isSafeInteger(value) && value >= minimum && value <= maximum;
}

function effectiveLimits(limits = {}) {
  const effective = {};
  for (const [key, minimum, maximum] of [
    ['graphicsInlineBytes', 0, 32 * 1024 * 1024],
    ['maxImageEdge', 1, 8192],
    ['maxGraphicsPlacements', 0, 1024],
    ['maxViewportPixels', 1, 16 * 1024 * 1024],
  ]) {
    const value = limits[key] ?? DEFAULT_LIMITS[key];
    if (!integer(value, minimum, maximum)) throw new Error(`Invalid graphics limit: ${key}`);
    effective[key] = value;
  }
  return effective;
}

/** Shared backing-store bound for image layers and cell backgrounds. */
export function boundedCanvasSize(width, height, limits = DEFAULT_LIMITS) {
  if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0
      || width > 65535 || height > 65535) {
    throw new Error('Invalid graphics viewport');
  }
  const maximum = limits.maxViewportPixels ?? DEFAULT_LIMITS.maxViewportPixels;
  if (!integer(maximum, 1, 16 * 1024 * 1024)) throw new Error('Invalid graphics pixel limit');
  const scale = Math.min(1, Math.sqrt(maximum / (width * height)));
  const pixelWidth = Math.max(1, Math.min(maximum, Math.floor(width * scale)));
  return {
    width: pixelWidth,
    height: Math.max(1, Math.min(Math.floor(maximum / pixelWidth), Math.floor(height * scale))),
  };
}

function validate(image, remaining, limits) {
  if (!image || !layers.includes(image.layer)
      || !integer(image.imageWidth, 1, limits.maxImageEdge)
      || !integer(image.imageHeight, 1, limits.maxImageEdge)) {
    throw new Error('Invalid graphics placement');
  }
  const bytes = image.imageWidth * image.imageHeight * 4;
  if (bytes > remaining || typeof image.rgba !== 'string'
      || image.rgba.length !== Math.ceil(bytes / 3) * 4
      || !integer(image.x, -(2 ** 40), 2 ** 40) || !integer(image.y, -(2 ** 40), 2 ** 40)
      || !integer(image.width, 1, 0xffffffff) || !integer(image.height, 1, 0xffffffff)
      || !integer(image.sourceX, 0, image.imageWidth - 1)
      || !integer(image.sourceY, 0, image.imageHeight - 1)
      || !integer(image.sourceWidth, 1, image.imageWidth - image.sourceX)
      || !integer(image.sourceHeight, 1, image.imageHeight - image.sourceY)
      || !integer(image.z, -0x80000000, 0x7fffffff)) {
    throw new Error('Graphics placement exceeds limits');
  }
  return bytes;
}

/** Draw only bounded RGBA pixels supplied by the host, never image URLs. */
export function createGraphics({ terminal, signal, limits = {} }) {
  limits = effectiveLimits(limits);
  const canvases = layers.map((layer, index) => {
    const canvas = document.createElement('canvas');
    canvas.dataset.graphicsLayer = layer;
    canvas.setAttribute('aria-hidden', 'true');
    Object.assign(canvas.style, {
      position: 'absolute', left: '0', top: '0', pointerEvents: 'none',
      zIndex: String(index * 2),
    });
    terminal.append(canvas);
    return canvas;
  });
  const contexts = canvases.map(canvas => canvas.getContext('2d'));
  const source = document.createElement('canvas');
  const sourceContext = source.getContext('2d');
  let disposed = false;

  function dispose() {
    if (disposed) return;
    disposed = true;
    for (const canvas of canvases) {
      canvas.width = canvas.height = 0;
      canvas.remove();
    }
    source.width = source.height = 0;
    signal?.removeEventListener('abort', dispose);
  }

  function render(images, { columns, rows, cellWidth, cellHeight }) {
    if (disposed) return;
    for (let index = 0; index < canvases.length; index++) {
      contexts[index].clearRect(0, 0, canvases[index].width, canvases[index].height);
    }
    if (!Array.isArray(images) || images.length > limits.maxGraphicsPlacements) {
      throw new Error('Too many graphics placements');
    }
    if (images.length === 0) {
      source.width = source.height = 0;
      return;
    }
    const width = columns * cellWidth;
    const height = rows * cellHeight;
    // Keep three viewport canvases bounded, including very large font/grid sizes.
    const { width: pixelWidth, height: pixelHeight } = boundedCanvasSize(width, height, limits);
    for (let index = 0; index < canvases.length; index++) {
      const canvas = canvases[index];
      if (canvas.width !== pixelWidth) canvas.width = pixelWidth;
      if (canvas.height !== pixelHeight) canvas.height = pixelHeight;
      canvas.style.width = `${width}px`;
      canvas.style.height = `${height}px`;
    }
    let remaining = limits.graphicsInlineBytes;
    for (const image of images) remaining -= validate(image, remaining, limits);
    const ordered = [...images].sort((a, b) => layers.indexOf(a.layer) - layers.indexOf(b.layer) || a.z - b.z);
    const scaleX = pixelWidth / (columns * 8);
    const scaleY = pixelHeight / (rows * 16);
    try {
      for (const image of ordered) {
        const binary = atob(image.rgba);
        const bytes = image.imageWidth * image.imageHeight * 4;
        if (binary.length !== bytes) throw new Error('Invalid graphics pixels');
        const rgba = new Uint8ClampedArray(bytes);
        for (let index = 0; index < bytes; index++) rgba[index] = binary.charCodeAt(index);
        source.width = image.sourceWidth;
        source.height = image.sourceHeight;
        // Crop before scaling so interpolation cannot sample outside the source rectangle.
        sourceContext.putImageData(new ImageData(rgba, image.imageWidth, image.imageHeight),
          -image.sourceX, -image.sourceY, image.sourceX, image.sourceY, image.sourceWidth, image.sourceHeight);
        contexts[layers.indexOf(image.layer)].drawImage(source,
          0, 0, image.sourceWidth, image.sourceHeight,
          image.x * scaleX, image.y * scaleY, image.width * scaleX, image.height * scaleY);
      }
    } catch (error) {
      for (let index = 0; index < canvases.length; index++) {
        contexts[index].clearRect(0, 0, canvases[index].width, canvases[index].height);
      }
      throw error;
    } finally {
      source.width = source.height = 0;
    }
  }

  signal?.addEventListener('abort', dispose, { once: true });
  if (signal?.aborted) dispose();
  return { render, dispose };
}
