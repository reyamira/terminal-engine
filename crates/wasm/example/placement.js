function usable({ geometry, rect }) {
  return geometry.columns > 0 && geometry.rows > 0
    && Number.isFinite(geometry.columns) && Number.isFinite(geometry.rows)
    && geometry.cellWidth > 0 && geometry.cellHeight > 0
    && Number.isFinite(geometry.cellWidth) && Number.isFinite(geometry.cellHeight)
    && geometry.width > 0 && geometry.height > 0
    && Number.isFinite(geometry.width) && Number.isFinite(geometry.height)
    && Number.isFinite(geometry.originX) && Number.isFinite(geometry.originY)
    && rect.width > 0 && rect.height > 0
    && Number.isFinite(rect.width) && Number.isFinite(rect.height)
    && Number.isFinite(rect.left) && Number.isFinite(rect.top);
}

function contains(rect, x, y) {
  return x >= rect.left && y >= rect.top
    && x < rect.left + rect.width && y < rect.top + rect.height;
}

/** Map fractional cell coordinates to workspace pixels. The cell origin is its top-left corner. */
export function cellToWorkspace(placement, column, row) {
  if (!usable(placement) || !Number.isFinite(column) || !Number.isFinite(row)) return null;
  const { geometry, rect, clip } = placement;
  const x = rect.left + (geometry.originX + geometry.cellWidth * column) * rect.width / geometry.width;
  const y = rect.top + (geometry.originY + geometry.cellHeight * row) * rect.height / geometry.height;
  return {
    x, y,
    visible: column >= 0 && row >= 0 && column < geometry.columns && row < geometry.rows
      && contains(rect, x, y) && (!clip || contains(clip, x, y)),
  };
}

/** Map workspace pixels to fractional cell coordinates, excluding clipped or out-of-grid points. */
export function workspaceToCell(placement, x, y) {
  if (!usable(placement) || !Number.isFinite(x) || !Number.isFinite(y)) return null;
  const { geometry, rect, clip } = placement;
  if (!contains(rect, x, y) || (clip && !contains(clip, x, y))) return null;
  const left = rect.left + (geometry.originX + geometry.cellWidth * 0) * rect.width / geometry.width;
  const top = rect.top + (geometry.originY + geometry.cellHeight * 0) * rect.height / geometry.height;
  const right = rect.left + (geometry.originX + geometry.cellWidth * geometry.columns) * rect.width / geometry.width;
  const bottom = rect.top + (geometry.originY + geometry.cellHeight * geometry.rows) * rect.height / geometry.height;
  if (x < left || y < top || x >= right || y >= bottom) return null;
  // Normalize from the same projected edges so the included start maps exactly to zero.
  const column = (x - left) / (right - left) * geometry.columns;
  const row = (y - top) / (bottom - top) * geometry.rows;
  return { column, row };
}
