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

fn decode(value: vec3<f32>) -> vec3<f32> {
    return select(pow((value + 0.055) / 1.055, vec3<f32>(2.4)), value / 12.92, value <= vec3<f32>(0.04045));
}
fn encode(value: vec3<f32>) -> vec3<f32> {
    return select(1.055 * pow(max(value, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) - 0.055, value * 12.92, value <= vec3<f32>(0.0031308));
}

@fragment fn fs_main(input: VertexOutput) -> @location(0) vec4<f32> {
    // sRGBA hardware filtering interpolates straight linear RGB and alpha separately.
    let source = textureSample(image, image_sampler, input.uv);
    let previous = textureLoad(destination, vec2<i32>(input.position.xy), 0);
    let target_linear = decode(previous.rgb / max(previous.a, 0.000001)) * previous.a;
    let alpha = source.a + previous.a * (1.0 - source.a);
    let linear = source.rgb * source.a + target_linear * (1.0 - source.a);
    // The retained output follows tiny-skia: premultiplied sRGB code values.
    return vec4<f32>(encode(linear / max(alpha, 0.000001)) * alpha, alpha);
}
