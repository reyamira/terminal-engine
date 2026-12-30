struct VertexInput {
    @builtin(vertex_index) vertex_idx: u32,
    @location(0) pos: vec2<i32>,
    @location(1) dim: u32,
    @location(2) uv: u32,
    @location(3) color: u32,
    @location(4) content_type_with_srgb: u32,
    @location(5) depth: f32,
    @location(6) background_luminance: f32,
}

struct VertexOutput {
    @invariant @builtin(position) position: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) @interpolate(flat) content_type: u32,
    @location(3) @interpolate(flat) background_luminance: f32,
};

struct Params {
    screen_resolution: vec2<u32>,
    _pad: vec2<u32>,
};

@group(0) @binding(0)
var color_atlas_texture: texture_2d<f32>;

@group(0) @binding(1)
var mask_atlas_texture: texture_2d<f32>;

@group(0) @binding(2)
var atlas_sampler: sampler;

@group(1) @binding(0)
var<uniform> params: Params;

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        return c / 12.92;
    } else {
        return pow((c + 0.055) / 1.055, 2.4);
    }
}

fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.0031308 { return c * 12.92; }
    return 1.055 * pow(c, 1.0 / 2.4) - 0.055;
}

@vertex
fn vs_main(in_vert: VertexInput) -> VertexOutput {
    var pos = in_vert.pos;
    let width = in_vert.dim & 0xffffu;
    let height = (in_vert.dim & 0xffff0000u) >> 16u;
    let color = in_vert.color;
    var uv = vec2<u32>(in_vert.uv & 0xffffu, (in_vert.uv & 0xffff0000u) >> 16u);
    let v = in_vert.vertex_idx;

    let corner_position = vec2<u32>(
        in_vert.vertex_idx & 1u,
        (in_vert.vertex_idx >> 1u) & 1u,
    );

    let corner_offset = vec2<u32>(width, height) * corner_position;

    uv = uv + corner_offset;
    pos = pos + vec2<i32>(corner_offset);

    var position = vec4<f32>(
        2.0 * vec2<f32>(pos) / vec2<f32>(params.screen_resolution) - 1.0,
        in_vert.depth,
        1.0,
    );

    position.y *= -1.0;

    let content_type = in_vert.content_type_with_srgb & 0xffffu;
    let srgb = (in_vert.content_type_with_srgb & 0xffff0000u) >> 16u;

    var vertex_color: vec4<f32>;
    switch srgb {
        case 0u: {
            vertex_color = vec4<f32>(
                f32((color & 0x00ff0000u) >> 16u) / 255.0,
                f32((color & 0x0000ff00u) >> 8u) / 255.0,
                f32(color & 0x000000ffu) / 255.0,
                f32((color & 0xff000000u) >> 24u) / 255.0,
            );
        }
        case 1u: {
            vertex_color = vec4<f32>(
                srgb_to_linear(f32((color & 0x00ff0000u) >> 16u) / 255.0),
                srgb_to_linear(f32((color & 0x0000ff00u) >> 8u) / 255.0),
                srgb_to_linear(f32(color & 0x000000ffu) / 255.0),
                f32((color & 0xff000000u) >> 24u) / 255.0,
            );
        }
        default: {}
    }

    var dim: vec2<u32> = vec2(0u);
    switch content_type {
        case 0u: {
            dim = textureDimensions(color_atlas_texture);
            break;
        }
        case 1u: {
            dim = textureDimensions(mask_atlas_texture);
            break;
        }
        default: {}
    }

    // Avoid a function-local struct with explicit layout in SPIR-V 1.5+.
    return VertexOutput(position, vertex_color, vec2<f32>(uv) / vec2<f32>(dim), content_type, in_vert.background_luminance);
}

// Take fields, not VertexOutput, for the same reason.
fn glyph_color(color: vec4<f32>, uv: vec2<f32>, content_type: u32, background: f32) -> vec4<f32> {
    switch content_type {
        case 0u: {
            return textureSampleLevel(color_atlas_texture, atlas_sampler, uv, 0.0);
        }
        case 1u: {
            var coverage = textureSampleLevel(mask_atlas_texture, atlas_sampler, uv, 0.0).x;
            let foreground = dot(color.rgb * color.a, vec3<f32>(0.2126, 0.7152, 0.0722));
            if background >= 0.0 && abs(foreground - background) > 0.001 {
                let blended = srgb_to_linear(linear_to_srgb(foreground) * coverage + linear_to_srgb(background) * (1.0 - coverage));
                coverage = clamp((blended - background) / (foreground - background), 0.0, 1.0);
            }
            return vec4<f32>(color.rgb, color.a * coverage);
        }
        default: {
            return vec4<f32>(0.0);
        }
    }
}

@fragment
fn fs_main(in_frag: VertexOutput) -> @location(0) vec4<f32> {
    return glyph_color(in_frag.color, in_frag.uv, in_frag.content_type, in_frag.background_luminance);
}

@fragment
fn fs_coverage(in_frag: VertexOutput) -> @location(0) vec4<f32> {
    return vec4<f32>(glyph_color(in_frag.color, in_frag.uv, in_frag.content_type, in_frag.background_luminance).a);
}
