const MAX_DECODED_BYTES = 8 * 1024 * 1024;
const MAX_IMAGE_EDGE = 2048;
const MAX_PLACEMENTS = 128;
const MAX_VIEWPORT_PIXELS = 4 * 1024 * 1024;
const layers = ['belowBackground', 'belowText', 'aboveText'];

function integer(value, minimum, maximum) {
  return Number.isSafeInteger(value) && value >= minimum && value <= maximum;
}

/** Shared backing-store bound for image layers and cell backgrounds. */
export function boundedCanvasSize(width, height) {
  if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0
      || width > 65535 || height > 65535) {
    throw new Error('Invalid graphics viewport');
  }
  const scale = Math.min(1, Math.sqrt(MAX_VIEWPORT_PIXELS / (width * height)));
  return {
    width: Math.max(1, Math.floor(width * scale)),
    height: Math.max(1, Math.floor(height * scale)),
  };
}

function validate(image, remaining) {
  if (!image || !layers.includes(image.layer)
      || !integer(image.imageWidth, 1, MAX_IMAGE_EDGE)
      || !integer(image.imageHeight, 1, MAX_IMAGE_EDGE)) {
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
export function createGraphics({ terminal, signal }) {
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
    if (!Array.isArray(images) || images.length > MAX_PLACEMENTS) {
      throw new Error('Too many graphics placements');
    }
    if (images.length === 0) {
      source.width = source.height = 0;
      return;
    }
    const width = columns * cellWidth;
    const height = rows * cellHeight;
    // Keep three viewport canvases bounded, including very large font/grid sizes.
    const { width: pixelWidth, height: pixelHeight } = boundedCanvasSize(width, height);
    for (let index = 0; index < canvases.length; index++) {
      const canvas = canvases[index];
      if (canvas.width !== pixelWidth) canvas.width = pixelWidth;
      if (canvas.height !== pixelHeight) canvas.height = pixelHeight;
      canvas.style.width = `${width}px`;
      canvas.style.height = `${height}px`;
    }
    let remaining = MAX_DECODED_BYTES;
    for (const image of images) remaining -= validate(image, remaining);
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
