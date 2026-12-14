struct PpuOverlayUniform {
    // x: logical_w_px, y: logical_h_px, z: tex_w_px, w: tex_h_px
    dims: vec4<f32>,
    // x: scroll_x_px, y: scroll_y_px, z: scanline_offset_px, w: wrap (> 0.5)
    scroll: vec4<f32>,
    // x: indexed_palette (> 0.5), y: blend_mode (0=Normal, 1=Additive, 2=Subtractive, 3=AlphaHalf, 4=Additive5Bit), z: opacity, w: 0.0
    mode: vec4<f32>,
}

@group(2) @binding(0) var overlay_texture: texture_2d<f32>;
@group(2) @binding(1) var palette_lut: texture_2d<f32>;
@group(2) @binding(2) var<uniform> u: PpuOverlayUniform;

fn rem_euclid_i32(v: i32, m: i32) -> i32 {
    let r = v % m;
    return select(r, r + m, r < 0);
}

@fragment
fn fragment(@location(2) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let logical_w = max(i32(round(u.dims.x)), 1);
    let logical_h = max(i32(round(u.dims.y)), 1);
    let tex_w = max(i32(round(u.dims.z)), 1);
    let tex_h = max(i32(round(u.dims.w)), 1);

    let px = clamp(
        vec2<i32>(floor(uv * vec2<f32>(f32(logical_w), f32(logical_h)))),
        vec2<i32>(0),
        vec2<i32>(logical_w - 1, logical_h - 1),
    );
    let raw_x = i32(round(u.scroll.x)) + px.x;
    let raw_y = i32(round(u.scroll.y)) + px.y + i32(round(u.scroll.z));

    var sx: i32;
    var sy: i32;
    if u.scroll.w > 0.5 {
        sx = rem_euclid_i32(raw_x, tex_w);
        sy = rem_euclid_i32(raw_y, tex_h);
    } else {
        if raw_x < 0 || raw_x >= tex_w || raw_y < 0 || raw_y >= tex_h {
            return vec4<f32>(0.0, 0.0, 0.0, 0.0);
        }
        sx = raw_x;
        sy = raw_y;
    }

    let raw = textureLoad(overlay_texture, vec2<i32>(sx, sy), 0);
    var color = raw;
    if u.mode.x > 0.5 {
        if raw.a <= 0.0 {
            return vec4<f32>(0.0, 0.0, 0.0, 0.0);
        }
        let idx = min(u32(round(raw.r * 255.0)), 255u);
        let pal = textureLoad(palette_lut, vec2<i32>(i32(idx), 0), 0);
        color = vec4<f32>(pal.rgb, pal.a * raw.a);
    }

    let opacity = clamp(u.mode.z, 0.0, 1.0);
    let blend_mode = u32(round(u.mode.y));
    let alpha_scale = select(1.0, 0.5, blend_mode == 3u);
    let out_a = color.a * opacity * alpha_scale;
    if out_a <= 0.0 {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    return vec4<f32>(color.rgb, out_a);
}
