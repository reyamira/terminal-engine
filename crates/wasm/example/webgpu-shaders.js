// Colors are linear and premultiplied while painting, as in the native renderer.
export const GRID_SHADER = /* wgsl */ `
struct Grid {
  target_size: vec2f,
  origin: vec2f,
  cell: vec2f,
  columns: u32,
  cursor_index: u32,
  cursor_color: vec4f,
  cursor_text: vec4f,
  cursor_style: u32,
  line: f32,
  underline: f32,
}
@group(0) @binding(0) var<uniform> grid: Grid;
@group(0) @binding(1) var atlas: texture_2d<f32>;

struct Cell {
  @builtin(vertex_index) vertex: u32,
  @builtin(instance_index) index: u32,
  @location(0) glyph: vec2u,
  @location(1) foreground: vec4f,
  @location(2) background: vec4f,
  @location(3) line_color: vec4f,
  @location(4) detail: u32,
}
struct Fragment {
  @builtin(position) position: vec4f,
  @location(0) @interpolate(flat) color: vec4f,
  @location(1) @interpolate(flat) glyph: vec2f,
  @location(2) @interpolate(flat) detail: u32,
  @location(3) local: vec2f,
  @location(4) @interpolate(flat) line_color: vec4f,
}

fn linear(color: vec4f) -> vec4f {
  let low = color.rgb / 12.92;
  let high = pow((color.rgb + 0.055) / 1.055, vec3f(2.4));
  return vec4f(select(high, low, color.rgb <= vec3f(0.04045)), color.a);
}
fn premultiply(color: vec4f) -> vec4f { return vec4f(color.rgb * color.a, color.a); }

fn quad(vertex: u32, index: u32, span: u32, color: vec4f, glyph: vec2u, detail: u32) -> Fragment {
  let corner = vec2f(f32(vertex & 1u), f32(vertex >> 1u));
  let local = corner * grid.cell * vec2f(f32(span), 1.0);
  let pixel = grid.origin + vec2f(f32(index % grid.columns), f32(index / grid.columns)) * grid.cell + local;
  var out: Fragment;
  out.position = vec4f(pixel / grid.target_size * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0), 0.0, 1.0);
  out.color = color;
  out.glyph = vec2f(glyph);
  out.detail = detail;
  out.local = local;
  return out;
}

@vertex fn vs_background(cell: Cell) -> Fragment {
  return quad(cell.vertex, cell.index, select(0u, 1u, cell.background.a > 0.0), linear(cell.background), vec2u(0), 0u);
}
@vertex fn vs_glyph(cell: Cell) -> Fragment {
  let covered = cell.index == grid.cursor_index && grid.cursor_style == 0u;
  let foreground = select(linear(cell.foreground), grid.cursor_text, covered);
  let span = select(cell.detail & 3u, 0u, cell.glyph.x == 0xffffu);
  return quad(cell.vertex, cell.index, span, foreground, cell.glyph, cell.detail);
}
@vertex fn vs_decoration(cell: Cell) -> Fragment {
  let span = select(0u, cell.detail & 3u, (cell.detail >> 3u) != 0u);
  // The underline can have its own color. The other lines follow the text.
  var out = quad(cell.vertex, cell.index, span, linear(cell.foreground), vec2u(0), cell.detail);
  out.line_color = linear(cell.line_color);
  return out;
}
// Drawn once, with the cursor's own cell as the instance, so it covers wide text.
@vertex fn vs_cursor(cell: Cell) -> Fragment {
  let span = max(1u, cell.detail & 3u);
  return quad(cell.vertex, cell.index, span, grid.cursor_color, vec2u(span, 0u), grid.cursor_style);
}

@fragment fn fs_fill(in: Fragment) -> @location(0) vec4f { return premultiply(in.color); }

@fragment fn fs_glyph(in: Fragment) -> @location(0) vec4f {
  let texel = textureLoad(atlas, vec2i(in.glyph + in.local), 0);
  if (in.detail & 4u) != 0u { return premultiply(vec4f(texel.rgb, texel.a * in.color.a)); }
  return premultiply(vec4f(in.color.rgb, in.color.a * texel.a));
}

fn within(value: f32, start: f32) -> bool { return value >= start && value < start + grid.line; }

@fragment fn fs_decoration(in: Fragment) -> @location(0) vec4f {
  let x = in.position.x - grid.origin.x;
  let y = in.local.y;
  var hit = false;
  var strike = false;
  switch (in.detail >> 3u) & 7u {
    case 1u: { hit = within(y, grid.underline); }
    case 2u: { hit = within(y, grid.underline) || within(y, grid.underline + 2.0 * grid.line); }
    case 3u: {
      let wave = grid.underline + grid.line * (1.0 + sin(x / grid.cell.x * 6.2831853));
      hit = abs(y - wave - 0.5 * grid.line) <= 0.6 * grid.line;
    }
    case 4u: { hit = within(y, grid.underline) && (x / grid.line) % 2.0 < 1.0; }
    case 5u: { hit = within(y, grid.underline) && (x / grid.cell.x * 2.0) % 1.0 < 0.6; }
    default: {}
  }
  if (in.detail & 64u) != 0u { strike = within(y, floor(grid.cell.y * 0.52)); }
  if (in.detail & 128u) != 0u { strike = strike || within(y, 0.0); }
  if !hit && !strike { discard; }
  return premultiply(select(in.line_color, in.color, strike));
}

@fragment fn fs_cursor(in: Fragment) -> @location(0) vec4f {
  let size = grid.cell * vec2f(in.glyph.x, 1.0);
  let inside = in.local.x >= grid.line && in.local.x < size.x - grid.line
    && in.local.y >= grid.line && in.local.y < size.y - grid.line;
  if in.detail == 1u && in.local.x >= 2.0 * grid.line { discard; }
  if in.detail == 2u && in.local.y < size.y - 2.0 * grid.line { discard; }
  if in.detail == 3u && inside { discard; }
  return premultiply(in.color);
}
`;

export const IMAGE_SHADER = /* wgsl */ `
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var image_sampler: sampler;
struct Fragment {
  @builtin(position) position: vec4f,
  @location(0) texel: vec2f,
  @location(1) @interpolate(flat) source: vec4f,
}
@vertex fn vs_main(@builtin(vertex_index) vertex: u32, @location(0) destination: vec4f,
    @location(1) source: vec4f) -> Fragment {
  let corner = vec2f(f32(vertex & 1u), f32(vertex >> 1u));
  return Fragment(vec4f(destination.xy + destination.zw * corner, 0.0, 1.0),
    source.xy + source.zw * corner, source);
}
@fragment fn fs_main(in: Fragment) -> @location(0) vec4f {
  // Filtering must not reach pixels outside the requested crop.
  let half = min(vec2f(0.5), in.source.zw * 0.5);
  let texel = clamp(in.texel, in.source.xy + half, in.source.xy + in.source.zw - half);
  let color = textureSampleLevel(image, image_sampler, texel / vec2f(textureDimensions(image)), 0.0);
  return vec4f(color.rgb * color.a, color.a);
}
`;
