@group(0) @binding(0) var image: texture_2d<f32>;

@vertex fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32((index << 1u) & 2u);
    let y = f32(index & 2u);
    return vec4<f32>(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}

@fragment fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let color = textureLoad(image, vec2<i32>(position.xy), 0);
    if color.a == 0.0 { return vec4<f32>(0.0); }
    let straight = max(color.rgb / color.a, vec3<f32>(0.0));
    let low = straight * 12.92;
    let high = 1.055 * pow(straight, vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055);
    return vec4<f32>(select(high, low, straight <= vec3<f32>(0.0031308)) * color.a, color.a);
}
