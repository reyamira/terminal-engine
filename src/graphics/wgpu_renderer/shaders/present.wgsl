@group(0) @binding(0) var image: texture_2d<f32>;
struct Parameters {
    origin: vec4<u32>,
    color: vec4<f32>,
};
@group(0) @binding(1) var<uniform> parameters: Parameters;

@vertex fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32((index << 1u) & 2u);
    let y = f32(index & 2u);
    return vec4<f32>(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}

fn linear(color: vec4<f32>) -> vec4<f32> {
    let low = color.rgb / 12.92;
    let high = pow((color.rgb + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
    return vec4<f32>(select(high, low, color.rgb <= vec3<f32>(0.04045)), color.a);
}

fn positioned(position: vec4<f32>) -> vec4<f32> {
    let local = vec2<u32>(position.xy) - parameters.origin.xy;
    if all(local < textureDimensions(image)) {
        return textureLoad(image, vec2<i32>(local), 0);
    }
    return parameters.color;
}

@fragment fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(image, vec2<i32>(position.xy), 0);
}

@fragment fn fs_srgb(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return linear(textureLoad(image, vec2<i32>(position.xy), 0));
}

@fragment fn fs_at(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return positioned(position);
}

@fragment fn fs_at_srgb(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return linear(positioned(position));
}

@fragment fn fs_fill() -> @location(0) vec4<f32> {
    return parameters.color;
}

@fragment fn fs_fill_srgb() -> @location(0) vec4<f32> {
    return linear(parameters.color);
}
