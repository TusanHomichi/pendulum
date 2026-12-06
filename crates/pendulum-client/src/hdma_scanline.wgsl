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
    let amp = params.mode_wave.y;
    let freq = params.mode_wave.z;
    let speed = params.mode_wave.w;
    let time = params.time_tint_window.x;
    let strength = clamp(params.time_tint_window.y, 0.0, 1.0);
    let win_radius = params.time_tint_window.z;
    let win_softness = params.time_tint_window.w;

    let grad_rgb = mix(params.top_tint.rgb, params.bottom_tint.rgb, v);
    let tau = 6.2831853;

    if mode == 1 {
        let wave = sin(v * tau * freq + time * speed);
        let caustic = 0.5 + 0.5 * sin(uv.x * tau * 3.0 + wave * max(amp, 0.5) * 0.65);
        let tint = clamp(grad_rgb + vec3<f32>(caustic * 0.12), vec3<f32>(0.0), vec3<f32>(1.0));
        let alpha = clamp(strength * (0.75 + 0.25 * abs(wave)), 0.0, 1.0);
        return vec4<f32>(tint, alpha);
    }

    if mode == 2 {
        let p1 = v * tau * freq - time * speed;
        let p2 = v * tau * freq * 1.7 - time * speed * 1.3;
        let wave = sin(p1) * 0.75 + cos(p2) * 0.25;
        let shimmer = 0.5 + 0.5 * sin(uv.x * tau * 2.0 + wave * max(amp, 0.5) * 0.5);
        let tint = clamp(grad_rgb + vec3<f32>(0.10, 0.03, 0.0) * shimmer, vec3<f32>(0.0), vec3<f32>(1.0));
        let alpha = clamp(strength * (0.75 + 0.25 * abs(wave)), 0.0, 1.0);
        return vec4<f32>(tint, alpha);
    }

    if mode == 3 {
        return vec4<f32>(grad_rgb, strength);
    }

    let dist = abs(v - 0.5);
    let edge0 = win_radius;
    let edge1 = max(win_radius + win_softness, edge0 + 0.0001);
    let window_alpha = smoothstep(edge0, edge1, dist);
    return vec4<f32>(grad_rgb, clamp(strength * window_alpha, 0.0, 1.0));
}
