struct PpuPlaneHdmaUniform {
    // x: plane_w_px, y: plane_h_px, z: plane_top_world_y, w: cam_top_world_y
    plane_viewport: vec4<f32>,
    // x: logical_h_px, y: hdma_active (> 0.5), z: indexed_palette (> 0.5)
    camera_window: vec4<f32>,
    scanline_scroll_px: array<vec4<f32>, 56>,
}

@group(2) @binding(0) var plane_texture: texture_2d<f32>;
@group(2) @binding(1) var plane_sampler: sampler;
@group(2) @binding(2) var<uniform> hdma: PpuPlaneHdmaUniform;
@group(2) @binding(3) var palette_lut: texture_2d<f32>;

@fragment
fn fragment(@location(2) uv: vec2<f32>) -> @location(0) vec4<f32> {
    var sample_uv = uv;
    if hdma.camera_window.y > 0.5 {
        let plane_w = max(hdma.plane_viewport.x, 1.0);
        let plane_h = max(hdma.plane_viewport.y, 1.0);
        let plane_top_y = hdma.plane_viewport.z;
        let cam_top_y = hdma.plane_viewport.w;
        let logical_h = max(hdma.camera_window.x, 1.0);

        let world_y = plane_top_y - uv.y * plane_h;
        let screen_v = clamp((cam_top_y - world_y) / logical_h, 0.0, 0.999999);
        let line = min(u32(floor(screen_v * 224.0)), 223u);
        let packed = hdma.scanline_scroll_px[line / 4u];
        let lane = line % 4u;
        let s01 = select(packed.x, packed.y, lane == 1u);
        let s23 = select(packed.z, packed.w, lane == 3u);
        let scroll_x_px = select(s01, s23, lane >= 2u);
        sample_uv.x = clamp(uv.x + scroll_x_px / plane_w, 0.0, 1.0);
    }
    let raw = textureSample(plane_texture, plane_sampler, sample_uv);
    if hdma.camera_window.z > 0.5 {
        if raw.a <= 0.0 {
            return vec4<f32>(0.0, 0.0, 0.0, 0.0);
        }
        let idx = min(u32(round(raw.r * 255.0)), 255u);
        let pal = textureLoad(palette_lut, vec2<i32>(i32(idx), 0), 0);
        return vec4<f32>(pal.rgb, pal.a * raw.a);
    }
    return raw;
}
