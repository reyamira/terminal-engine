@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var image_sampler: sampler;
@group(1) @binding(0) var destination: texture_2d<f32>;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex fn vs_main(@location(0) position: vec2<f32>, @location(1) uv: vec2<f32>) -> VertexOutput {
    // Avoid explicit layout decorations on function-local structs (wgpu #7696).
    return VertexOutput(vec4<f32>(position, 0.0, 1.0), uv);
}

@fragment fn fs_main(input: VertexOutput) -> @location(0) vec4<f32> {
    // Both textures decode sRGB in hardware. The destination is linear-premultiplied.
    let source = textureSample(image, image_sampler, input.uv);
    let previous = textureLoad(destination, vec2<i32>(input.position.xy), 0);
    return vec4<f32>(
        source.rgb * source.a + previous.rgb * (1.0 - source.a),
        source.a + previous.a * (1.0 - source.a),
    );
}

@fragment fn fs_opaque(input: VertexOutput) -> @location(0) vec4<f32> {
    // Proven opaque resources do not need a destination snapshot.
    return vec4<f32>(textureSample(image, image_sampler, input.uv).rgb, 1.0);
}
