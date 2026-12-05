@group(2) @binding(0) var plane_texture: texture_2d<f32>;
@group(2) @binding(1) var plane_sampler: sampler;

@fragment
fn fragment(@location(2) uv: vec2<f32>) -> @location(0) vec4<f32> {
    return textureSample(plane_texture, plane_sampler, uv);
}
