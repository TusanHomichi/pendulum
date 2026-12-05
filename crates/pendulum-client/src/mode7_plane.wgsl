struct Mode7Uniform {
    // x: cam_x_px, y: cam_y_px, z: yaw_rad, w: altitude_px
    cam_pos_yaw_alt: vec4<f32>,
    // x: horizon_fraction, y: focal_length, z: aspect_ratio, w: fog_strength
    horizon_focal_aspect_fog: vec4<f32>,
    // x: map_w_px, y: map_h_px, z: wrap_edges (> 0.5 wraps), w: unused
    map_size_wrap: vec4<f32>,
    sky_top: vec4<f32>,
    sky_horizon: vec4<f32>,
}

@group(2) @binding(0) var ground_texture: texture_2d<f32>;
@group(2) @binding(1) var ground_sampler: sampler;
@group(2) @binding(2) var<uniform> params: Mode7Uniform;

@fragment
fn fragment(@location(2) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let horizon = params.horizon_focal_aspect_fog.x;
    let focal = params.horizon_focal_aspect_fog.y;
    let aspect = params.horizon_focal_aspect_fog.z;
    let fog_strength = params.horizon_focal_aspect_fog.w;

    let sky_t = clamp(uv.y / max(horizon, 0.0001), 0.0, 1.0);
    let sky_color = mix(params.sky_top, params.sky_horizon, sky_t);

    let is_sky = uv.y <= horizon;
    let dy = max(uv.y - horizon, 0.0001);
    let sx = (uv.x - 0.5) * max(aspect, 0.0001);

    let alt = params.cam_pos_yaw_alt.w;
    let forward = (alt * focal) / dy;
    let right = (alt * sx) / dy;

    let yaw = params.cam_pos_yaw_alt.z;
    let fwd = vec2<f32>(sin(yaw), -cos(yaw));
    let right_vec = vec2<f32>(-fwd.y, fwd.x);
    let world = params.cam_pos_yaw_alt.xy + fwd * forward + right_vec * right;

    let raw_uv = vec2<f32>(
        world.x / max(params.map_size_wrap.x, 1.0),
        world.y / max(params.map_size_wrap.y, 1.0),
    );
    let wrapped_uv = raw_uv - floor(raw_uv);
    let use_wrap = params.map_size_wrap.z > 0.5;
    let sample_uv = select(raw_uv, wrapped_uv, use_wrap);

    let sampled = textureSampleLevel(ground_texture, ground_sampler, sample_uv, 0.0);
    let in_bounds = use_wrap
        || (raw_uv.x >= 0.0 && raw_uv.x <= 1.0 && raw_uv.y >= 0.0 && raw_uv.y <= 1.0);
    let base_ground = mix(params.sky_horizon, sampled, select(0.0, 1.0, in_bounds));

    let span = max(1.0 - horizon, 0.001);
    let norm_dy = clamp(dy / span, 0.0, 1.0);
    let fog = clamp(pow(1.0 - norm_dy, 2.4) * fog_strength, 0.0, 1.0);
    let ground_color = mix(base_ground, params.sky_horizon, fog);

    return select(ground_color, sky_color, is_sky);
}
