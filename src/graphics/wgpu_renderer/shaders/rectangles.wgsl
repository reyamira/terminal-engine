struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex fn vs_main(@location(0) position: vec2<f32>, @location(1) color: vec4<f32>) -> VertexOutput {
    let low = color.rgb / 12.92;
    let high = pow((color.rgb + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
    return VertexOutput(vec4<f32>(position, 0.0, 1.0), vec4<f32>(select(high, low, color.rgb <= vec3<f32>(0.04045)), color.a));
}

@fragment fn fs_main(input: VertexOutput) -> @location(0) vec4<f32> {
    return input.color;
}

@fragment fn fs_coverage(input: VertexOutput) -> @location(0) vec4<f32> {
    return vec4<f32>(input.color.a);
}
