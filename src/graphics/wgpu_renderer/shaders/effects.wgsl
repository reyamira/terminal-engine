struct EffectUniforms {
    resolution: vec2<f32>,
    time_seconds: f32,
    frame: u32,
    viewport_origin: vec2<f32>,
    viewport_size: vec2<f32>,
    cell_size: vec2<f32>,
    grid_size: vec2<u32>,
    delta_seconds: f32,
    focused: u32,
    _padding: vec2<u32>,
};
@group(0) @binding(0) var input_texture: texture_2d<f32>;
@group(0) @binding(1) var input_sampler: sampler;
@group(0) @binding(2) var<uniform> effect: EffectUniforms;

@vertex fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32((index << 1u) & 2u);
    let y = f32(index & 2u);
    return vec4<f32>(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}

@fragment fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let uv = position.xy / effect.resolution;
    let color = textureSampleLevel(input_texture, input_sampler, uv, 0.0);
    return postprocess(color, uv);
}
