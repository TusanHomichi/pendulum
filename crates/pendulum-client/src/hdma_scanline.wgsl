struct HdmaScanlineUniform {
    // x: preset (0=None, 1=WaterShimmer, 2=HeatWave, 3=VerticalGradient, 4=SpotlightWindow)
    // y: wave_amplitude_px, z: wave_frequency, w: wave_speed
    mode_wave: vec4<f32>,
    // x: time_secs, y: tint_strength, z: window_radius, w: window_softness
    time_tint_window: vec4<f32>,
    top_tint: vec4<f32>,
    bottom_tint: vec4<f32>,
}

@group(2) @binding(0) var<uniform> params: HdmaScanlineUniform;

@fragment
fn fragment(@location(2) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let mode = i32(params.mode_wave.x + 0.5);
    if mode <= 0 {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }

    let v = clamp(uv.y, 0.0, 1.0);
    let strength = clamp(params.time_tint_window.y, 0.0, 1.0);
    let grad_rgb = mix(params.top_tint.rgb, params.bottom_tint.rgb, v);

    // Horizontal scanline offsets for WaterShimmer/HeatWave (1, 2) are applied directly
    // to world tile planes in ppu_color_math.wgsl; this overlay supplies the matching
    // per-scanline vertical color gradient (1, 2, 3) and spotlight window mask (4).
    if mode == 4 {
        let win_radius = params.time_tint_window.z;
        let win_softness = params.time_tint_window.w;
        let dist = abs(v - 0.5);
        let edge0 = win_radius;
        let edge1 = max(win_radius + win_softness, edge0 + 0.0001);
        let window_alpha = smoothstep(edge0, edge1, dist);
        return vec4<f32>(grad_rgb, clamp(strength * window_alpha, 0.0, 1.0));
    }

    return vec4<f32>(grad_rgb, strength);
}
