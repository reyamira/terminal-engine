@group(0) @binding(0) var image: texture_2d<f32>;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex fn vs_main(@location(0) position: vec2<f32>, @location(1) uv: vec4<f32>) -> VertexOutput {
    return VertexOutput(vec4<f32>(position, 0.0, 1.0), uv.xy);
}

@fragment fn fs_main(input: VertexOutput) -> @location(0) vec4<f32> {
    return textureLoad(image, min(vec2<i32>(input.uv * 2.0), vec2<i32>(1)), 0);
}
