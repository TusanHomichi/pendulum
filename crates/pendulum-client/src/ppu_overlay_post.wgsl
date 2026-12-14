struct PpuOverlayUniform {
    // x: logical_w_px, y: logical_h_px, z: tex_w_px, w: tex_h_px
    dims: vec4<f32>,
    // x: scroll_x_px, y: scroll_y_px, z: scanline_offset_px, w: wrap (> 0.5)
    scroll: vec4<f32>,
    // x: indexed_palette (> 0.5), y: blend_mode (0=Normal, 1=Additive, 2=Subtractive, 3=AlphaHalf, 4=Additive5Bit), z: opacity, w: 0.0
    mode: vec4<f32>,
}

@group(2) @binding(0) var scene_texture: texture_2d<f32>;
@group(2) @binding(1) var overlay_texture: texture_2d<f32>;
@group(2) @binding(2) var palette_lut: texture_2d<f32>;
@group(2) @binding(3) var<uniform> u: PpuOverlayUniform;

fn rem_euclid_i32(v: i32, m: i32) -> i32 {
    let r = v % m;
    return select(r, r + m, r < 0);
}

fn linear_channel_to_srgb(c: f32) -> f32 {
    let x = clamp(c, 0.0, 1.0);
    if x <= 0.0031308 {
        return x * 12.92;
    }
    return 1.055 * pow(x, 1.0 / 2.4) - 0.055;
}

fn srgb_channel_to_linear(c: f32) -> f32 {
    let x = clamp(c, 0.0, 1.0);
    if x <= 0.04045 {
        return x / 12.92;
    }
    return pow((x + 0.055) / 1.055, 2.4);
}

fn linear_to_u8(c: vec3<f32>) -> vec3<u32> {
    let s = vec3<f32>(
        linear_channel_to_srgb(c.r),
        linear_channel_to_srgb(c.g),
        linear_channel_to_srgb(c.b),
    );
    return vec3<u32>(clamp(round(s * 255.0), vec3<f32>(0.0), vec3<f32>(255.0)));
}

fn u8_to_linear(c: vec3<u32>) -> vec3<f32> {
    let s = vec3<f32>(c) / 255.0;
    return vec3<f32>(
        srgb_channel_to_linear(s.r),
        srgb_channel_to_linear(s.g),
        srgb_channel_to_linear(s.b),
    );
}

fn u8_to_rgb5(c: vec3<u32>) -> vec3<u32> {
    return (c * 31u + vec3<u32>(127u)) / 255u;
}

fn expand_rgb5_to_u8(c5: vec3<u32>) -> vec3<u32> {
    return (c5 * 255u + vec3<u32>(15u)) / 31u;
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
    let dst = textureLoad(scene_texture, px, 0);

    let raw_x = i32(round(u.scroll.x)) + px.x;
    let raw_y = i32(round(u.scroll.y)) + px.y + i32(round(u.scroll.z));

    var sx: i32;
    var sy: i32;
    if u.scroll.w > 0.5 {
        sx = rem_euclid_i32(raw_x, tex_w);
        sy = rem_euclid_i32(raw_y, tex_h);
    } else {
        if raw_x < 0 || raw_x >= tex_w || raw_y < 0 || raw_y >= tex_h {
            return dst;
        }
        sx = raw_x;
        sy = raw_y;
    }

    let raw = textureLoad(overlay_texture, vec2<i32>(sx, sy), 0);
    var src = raw;
    if u.mode.x > 0.5 {
        if raw.a <= 0.0 {
            return dst;
        }
        let idx = min(u32(round(raw.r * 255.0)), 255u);
        let pal = textureLoad(palette_lut, vec2<i32>(i32(idx), 0), 0);
        src = vec4<f32>(pal.rgb, pal.a * raw.a);
    }

    let opacity = clamp(u.mode.z, 0.0, 1.0);
    let eff_a = clamp(src.a * opacity, 0.0, 1.0);
    if eff_a <= 0.0 {
        return dst;
    }

    let dst_u8 = linear_to_u8(dst.rgb);
    let src_u8 = linear_to_u8(src.rgb);
    let src_a_u8 = u32(clamp(round(src.a * 255.0), 0.0, 255.0));
    let dst_a_u8 = u32(clamp(round(dst.a * 255.0), 0.0, 255.0));
    let blend_mode = u32(round(u.mode.y));
    let full_opaque = opacity >= 1.0 && src_a_u8 == 255u && dst_a_u8 == 255u;

    if blend_mode == 3u {
        // BlendMode::AlphaHalf: exact SNES 5-bit (d5 + s5) >> 1 when opaque.
        if full_opaque {
            let out_u8 =
                expand_rgb5_to_u8((u8_to_rgb5(dst_u8) + u8_to_rgb5(src_u8)) >> vec3<u32>(1u));
            return vec4<f32>(u8_to_linear(out_u8), 1.0);
        }
        let a = eff_a * 0.5;
        let out_srgb = clamp(
            round(vec3<f32>(dst_u8) * (1.0 - a) + vec3<f32>(src_u8) * a),
            vec3<f32>(0.0),
            vec3<f32>(255.0),
        );
        return vec4<f32>(u8_to_linear(vec3<u32>(out_srgb)), max(dst.a, eff_a));
    }

    if blend_mode == 4u {
        // BlendMode::Additive5Bit: exact SNES 5-bit min(d5 + s5, 31) when opaque.
        if full_opaque {
            let out_u8 =
                expand_rgb5_to_u8(min(u8_to_rgb5(dst_u8) + u8_to_rgb5(src_u8), vec3<u32>(31u)));
            return vec4<f32>(u8_to_linear(out_u8), 1.0);
        }
        let out_srgb = clamp(
            round(vec3<f32>(dst_u8) + vec3<f32>(src_u8) * eff_a),
            vec3<f32>(0.0),
            vec3<f32>(255.0),
        );
        return vec4<f32>(u8_to_linear(vec3<u32>(out_srgb)), max(dst.a, eff_a));
    }

    if blend_mode == 1u {
        // BlendMode::Additive
        let out_srgb = clamp(
            round(vec3<f32>(dst_u8) + vec3<f32>(src_u8) * eff_a),
            vec3<f32>(0.0),
            vec3<f32>(255.0),
        );
        return vec4<f32>(u8_to_linear(vec3<u32>(out_srgb)), max(dst.a, eff_a));
    }

    if blend_mode == 2u {
        // BlendMode::Subtractive
        let out_srgb = clamp(
            round(vec3<f32>(dst_u8) - vec3<f32>(src_u8) * eff_a),
            vec3<f32>(0.0),
            vec3<f32>(255.0),
        );
        return vec4<f32>(u8_to_linear(vec3<u32>(out_srgb)), max(dst.a, eff_a));
    }

    // BlendMode::Normal
    if eff_a >= 1.0 {
        return vec4<f32>(src.rgb, 1.0);
    }
    let out_srgb = clamp(
        round(vec3<f32>(dst_u8) * (1.0 - eff_a) + vec3<f32>(src_u8) * eff_a),
        vec3<f32>(0.0),
        vec3<f32>(255.0),
    );
    return vec4<f32>(u8_to_linear(vec3<u32>(out_srgb)), max(dst.a, eff_a));
}
