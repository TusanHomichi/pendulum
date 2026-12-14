struct CrtPostUniform {
    // x: logical_w_px, y: logical_h_px, z: output_w_px, w: output_h_px
    dims: vec4<f32>,
    // x: shader_mode (0=CrispRaw, 1=CrtSubtle, 2=CrtClassic), y: scaling_filter (0=Integer, 1=SharpBilinear), z: pixel_aspect_x, w: local_bottom_blank_rows
    params: vec4<f32>,
    // x: curvature, y: vignette_strength, z: brightness_lift, w: scanline_strength
    crt_tuning: vec4<f32>,
}

@group(2) @binding(0) var scene_texture: texture_2d<f32>;
@group(2) @binding(1) var scene_sampler: sampler;
@group(2) @binding(2) var<uniform> params: CrtPostUniform;

const PI: f32 = 3.14159265;

fn warp_crt_uv(uv: vec2<f32>, curvature: f32) -> vec2<f32> {
    if curvature <= 0.0001 {
        return uv;
    }
    let centered = uv * 2.0 - vec2<f32>(1.0);
    let offset = centered.yx * curvature;
    let curved = centered + centered * (offset * offset);
    return curved * 0.5 + vec2<f32>(0.5);
}

@fragment
fn fragment(
    @builtin(position) frag_coord: vec4<f32>,
    @location(2) uv: vec2<f32>,
) -> @location(0) vec4<f32> {
    let logical_size = max(params.dims.xy, vec2<f32>(1.0));
    let output_size = max(params.dims.zw, vec2<f32>(1.0));
    let mode = i32(params.params.x + 0.5);
    let use_sharp_bilinear = params.params.y >= 0.5;

    let curvature = select(0.0, params.crt_tuning.x, mode > 0);
    let warped_uv = warp_crt_uv(uv, curvature);
    let in_bounds =
        warped_uv.x >= 0.0 && warped_uv.x <= 1.0 && warped_uv.y >= 0.0 && warped_uv.y <= 1.0;
    let blank_rows = max(params.params.w, 0.0);
    let visible_rows = max(logical_size.y - blank_rows, 0.0);
    let in_visible_rows = blank_rows <= 0.0 || warped_uv.y * logical_size.y < visible_rows;
    let visible = in_bounds && in_visible_rows;
    let clamped_uv = clamp(warped_uv, vec2<f32>(0.0), vec2<f32>(1.0));

    let nearest_uv = (floor(clamped_uv * logical_size) + vec2<f32>(0.5)) / logical_size;
    let texel_pos = clamped_uv * logical_size - vec2<f32>(0.5);
    let box_size = clamp(logical_size / output_size, vec2<f32>(1e-5), vec2<f32>(1.0));
    let subtexel = fract(texel_pos);
    let sharp_offset = smoothstep(vec2<f32>(1.0) - box_size, vec2<f32>(1.0), subtexel);
    let sharp_uv = (floor(texel_pos) + vec2<f32>(0.5) + sharp_offset) / logical_size;

    let sample_uv = select(nearest_uv, sharp_uv, use_sharp_bilinear);
    let max_sample_v = select(
        1.0,
        max((visible_rows - 0.5) / logical_size.y, 0.0),
        blank_rows > 0.0,
    );
    let safe_sample_uv = vec2<f32>(
        clamp(sample_uv.x, 0.0, 1.0),
        clamp(sample_uv.y, 0.0, max_sample_v),
    );
    // Keep textureSample in uniform control flow across all GPU shader backends.
    let raw_sample = textureSample(scene_texture, scene_sampler, safe_sample_uv);
    var color = raw_sample.rgb * select(0.0, 1.0, visible);

    if mode <= 0 {
        return vec4<f32>(color, 1.0);
    }

    // Luminance-modulated scanline beam profile across logical SNES vertical lines.
    let scan_phase = warped_uv.y * logical_size.y * PI;
    let scan_wave = abs(sin(scan_phase));
    let luma = dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
    let scan_strength = clamp(params.crt_tuning.w, 0.0, 0.95);
    let beam_weight = mix(1.0 - scan_strength * (1.0 - luma * 0.45), 1.0 + 0.06 * luma, scan_wave);
    color = color * beam_weight;

    // Subtle RGB aperture grille aligned to output pixel sub-columns.
    let triad = i32(floor(frag_coord.x)) % 3;
    let grille_strength = select(0.05, 0.11, mode >= 2);
    var grille = vec3<f32>(1.0 - grille_strength);
    if triad == 0 {
        grille.r = 1.0 + grille_strength * 0.5;
    } else if triad == 1 {
        grille.g = 1.0 + grille_strength * 0.5;
    } else {
        grille.b = 1.0 + grille_strength * 0.5;
    }
    color = color * grille * params.crt_tuning.z;

    // Soft CRT corner vignette falloff.
    let corner = warped_uv * (vec2<f32>(1.0) - warped_uv);
    let vig_base = clamp(corner.x * corner.y * 16.0, 0.0, 1.0);
    let vignette = mix(1.0, pow(vig_base, 0.22), clamp(params.crt_tuning.y, 0.0, 1.0));
    color = clamp(color * vignette * select(0.0, 1.0, visible), vec3<f32>(0.0), vec3<f32>(1.0));

    return vec4<f32>(color, 1.0);
}
