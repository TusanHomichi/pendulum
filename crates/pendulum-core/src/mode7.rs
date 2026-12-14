use std::collections::BTreeMap;
use std::f32::consts::TAU;

use pendulum_schema::{MapDef, Mode7Config, PaletteDef, Rgba8};
use serde::{Deserialize, Serialize};

use crate::ppu::{TileSheet, blend_pixel, rasterize_map_planes_with_clocks};
use crate::sim::Direction;
use crate::sim::types::{SUBPIXELS_PER_PIXEL, subpx_to_px};

/// Fixed normalized screen-Y coordinate (`0.0 = top`, `1.0 = bottom`) where the craft hovers.
pub const MODE7_CRAFT_SCREEN_V: f32 = 0.78;

/// Yaw rotation per tick during flight (`65536` units = full revolution, ~4.0 deg/tick).
pub const FLIGHT_TURN_STEP_ANGLE: u16 = 728;

/// Cruise airspeed in subpixels per 60Hz tick (3.0 px/tick).
pub const FLIGHT_CRUISE_SPEED_SUBPX: i32 = 48;

/// Reverse trim airspeed in subpixels per 60Hz tick (1.25 px/tick).
pub const FLIGHT_REVERSE_SPEED_SUBPX: i32 = 20;

/// Duration (in 60Hz ticks) for Mode 7 takeoff ascent and landing descent transitions.
pub const FLIGHT_TRANSITION_TICKS: u16 = 24;

/// Flight lifecycle state on an overworld map.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlightPhase {
    #[default]
    Docked,
    TakingOff,
    Cruising,
    Landing,
}

/// Deterministic 60Hz vehicle & Mode 7 flight state for the active overworld map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverworldFlightState {
    pub phase: FlightPhase,
    pub craft_x_subpx: i32,
    pub craft_y_subpx: i32,
    pub prev_craft_x_subpx: i32,
    pub prev_craft_y_subpx: i32,
    /// Heading angle in `1/65536` turns (`0` = North `-Y`, `16384` = East `+X`, `32768` = South `+Y`).
    pub yaw_angle: u16,
    pub prev_yaw_angle: u16,
    pub altitude_subpx: i32,
    pub prev_altitude_subpx: i32,
    pub transition_ticks: u16,
    pub landing_start_x_subpx: i32,
    pub landing_start_y_subpx: i32,
    pub landing_target_x_subpx: i32,
    pub landing_target_y_subpx: i32,
    pub turn_input: i8,
}

impl OverworldFlightState {
    pub fn docked_at(x_subpx: i32, y_subpx: i32) -> Self {
        Self {
            phase: FlightPhase::Docked,
            craft_x_subpx: x_subpx,
            craft_y_subpx: y_subpx,
            prev_craft_x_subpx: x_subpx,
            prev_craft_y_subpx: y_subpx,
            yaw_angle: 0,
            prev_yaw_angle: 0,
            altitude_subpx: 0,
            prev_altitude_subpx: 0,
            transition_ticks: 0,
            landing_start_x_subpx: x_subpx,
            landing_start_y_subpx: y_subpx,
            landing_target_x_subpx: x_subpx,
            landing_target_y_subpx: y_subpx,
            turn_input: 0,
        }
    }

    pub const fn is_airborne(&self) -> bool {
        !matches!(self.phase, FlightPhase::Docked)
    }

    pub fn craft_pos_px(&self) -> (f32, f32) {
        subpx_to_px(self.craft_x_subpx, self.craft_y_subpx)
    }

    pub fn craft_pos_interpolated_px(
        &self,
        alpha: f32,
        map_w_px: f32,
        map_h_px: f32,
        wrap_edges: bool,
    ) -> (f32, f32) {
        let a = alpha.clamp(0.0, 1.0);
        let (px, py) = subpx_to_px(self.prev_craft_x_subpx, self.prev_craft_y_subpx);
        let (cx, cy) = subpx_to_px(self.craft_x_subpx, self.craft_y_subpx);
        if !wrap_edges || map_w_px <= 0.0 || map_h_px <= 0.0 {
            return (px + (cx - px) * a, py + (cy - py) * a);
        }
        let dx = shortest_wrapped_delta(cx - px, map_w_px);
        let dy = shortest_wrapped_delta(cy - py, map_h_px);
        (
            (px + dx * a).rem_euclid(map_w_px),
            (py + dy * a).rem_euclid(map_h_px),
        )
    }

    pub fn yaw_rad(&self) -> f32 {
        angle_u16_to_rad(f32::from(self.yaw_angle))
    }

    pub fn yaw_interpolated_rad(&self, alpha: f32) -> f32 {
        let a = alpha.clamp(0.0, 1.0);
        let delta = self.yaw_angle.wrapping_sub(self.prev_yaw_angle) as i16;
        let angle = (f32::from(self.prev_yaw_angle) + f32::from(delta) * a).rem_euclid(65536.0);
        angle_u16_to_rad(angle)
    }

    pub fn altitude_px(&self) -> f32 {
        self.altitude_subpx as f32 / SUBPIXELS_PER_PIXEL as f32
    }

    pub fn altitude_interpolated_px(&self, alpha: f32) -> f32 {
        let a = alpha.clamp(0.0, 1.0);
        let prev = self.prev_altitude_subpx as f32 / SUBPIXELS_PER_PIXEL as f32;
        let curr = self.altitude_px();
        prev + (curr - prev) * a
    }

    pub fn compass_label(&self) -> &'static str {
        const LABELS: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
        let octant = (self.yaw_angle.wrapping_add(4096) >> 13) as usize;
        LABELS[octant & 7]
    }
}

/// Perspective ground-plane camera derived from the craft position, heading, and altitude.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mode7Camera {
    pub x_px: f32,
    pub y_px: f32,
    pub yaw_rad: f32,
    pub altitude_px: f32,
}

impl Mode7Camera {
    /// Places the perspective camera behind the craft so the craft sits at [`MODE7_CRAFT_SCREEN_V`].
    pub fn from_craft(
        craft_x_px: f32,
        craft_y_px: f32,
        yaw_rad: f32,
        altitude_px: f32,
        cfg: &Mode7Config,
    ) -> Self {
        let eff_alt = altitude_px.max(6.0);
        let dy_craft = (MODE7_CRAFT_SCREEN_V - cfg.horizon_fraction).max(0.08);
        let trail_px = (eff_alt * cfg.focal_length) / dy_craft;
        let fwd_x = yaw_rad.sin();
        let fwd_y = -yaw_rad.cos();
        Self {
            x_px: craft_x_px - fwd_x * trail_px,
            y_px: craft_y_px - fwd_y * trail_px,
            yaw_rad,
            altitude_px: eff_alt,
        }
    }
}

pub(crate) fn direction_to_yaw_angle(dir: Direction) -> u16 {
    match dir {
        Direction::Up => 0,
        Direction::Right => 16384,
        Direction::Down => 32768,
        Direction::Left => 49152,
    }
}

pub(crate) fn yaw_angle_to_direction(yaw_angle: u16) -> Direction {
    let quad = (yaw_angle.wrapping_add(8192) >> 14) & 3;
    match quad {
        0 => Direction::Up,
        1 => Direction::Right,
        2 => Direction::Down,
        _ => Direction::Left,
    }
}

fn angle_u16_to_rad(angle: f32) -> f32 {
    (angle / 65536.0) * TAU
}

fn shortest_wrapped_delta(delta: f32, period: f32) -> f32 {
    if period <= 0.0 {
        return delta;
    }
    (delta + 0.5 * period).rem_euclid(period) - 0.5 * period
}

/// Unprojects normalized screen coordinates `u, v in 0..=1` (`v = 0` top, `v = 1` bottom)
/// onto Mode 7 ground UVs `(map_u, map_v)` and horizon fog intensity `0.0..=1.0`.
///
/// Returns `None` when the pixel is at or above `cfg.horizon_fraction`.
pub fn mode7_unproject_uv(
    u: f32,
    v: f32,
    aspect: f32,
    cam: &Mode7Camera,
    cfg: &Mode7Config,
    map_w_px: f32,
    map_h_px: f32,
) -> Option<(f32, f32, f32)> {
    if v <= cfg.horizon_fraction {
        return None;
    }
    let dy = (v - cfg.horizon_fraction).max(1e-4);
    let sx = (u - 0.5) * aspect.max(1e-4);
    let forward = (cam.altitude_px * cfg.focal_length) / dy;
    let right = (cam.altitude_px * sx) / dy;

    let fwd_x = cam.yaw_rad.sin();
    let fwd_y = -cam.yaw_rad.cos();
    let right_x = -fwd_y;
    let right_y = fwd_x;

    let world_x = cam.x_px + fwd_x * forward + right_x * right;
    let world_y = cam.y_px + fwd_y * forward + right_y * right;

    let mut map_u = world_x / map_w_px.max(1.0);
    let mut map_v = world_y / map_h_px.max(1.0);
    if cfg.wrap_edges {
        map_u = map_u.rem_euclid(1.0);
        map_v = map_v.rem_euclid(1.0);
    }

    let span = (1.0 - cfg.horizon_fraction).max(1e-3);
    let norm_dy = (dy / span).clamp(0.0, 1.0);
    let fog = ((1.0 - norm_dy).powf(2.4) * cfg.fog_strength).clamp(0.0, 1.0);

    Some((map_u, map_v, fog))
}

/// Projects top-down world pixel coordinates onto normalized Mode 7 screen coordinates `(u, v)`
/// along with forward camera distance in pixels, or `None` if behind the camera plane.
pub fn mode7_project_world(
    world_x: f32,
    world_y: f32,
    aspect: f32,
    cam: &Mode7Camera,
    cfg: &Mode7Config,
    map_w_px: f32,
    map_h_px: f32,
) -> Option<(f32, f32, f32)> {
    let mut dx = world_x - cam.x_px;
    let mut dy_w = world_y - cam.y_px;
    if cfg.wrap_edges {
        dx = shortest_wrapped_delta(dx, map_w_px);
        dy_w = shortest_wrapped_delta(dy_w, map_h_px);
    }

    let fwd_x = cam.yaw_rad.sin();
    let fwd_y = -cam.yaw_rad.cos();
    let right_x = -fwd_y;
    let right_y = fwd_x;

    let forward = dx * fwd_x + dy_w * fwd_y;
    if forward <= 1.0 {
        return None;
    }
    let right = dx * right_x + dy_w * right_y;
    let dy = (cam.altitude_px * cfg.focal_length) / forward;
    let v = cfg.horizon_fraction + dy;
    let sx = (right * dy) / cam.altitude_px.max(1e-4);
    let u = 0.5 + sx / aspect.max(1e-4);
    Some((u, v, forward))
}

/// Flattens all map planes into a single opaque RGBA ground texture suitable for Mode 7 projection.
pub fn composite_mode7_ground_rgba(
    map: &MapDef,
    palette: Option<&PaletteDef>,
    tick: u64,
    tilesets: &BTreeMap<String, TileSheet>,
) -> (u32, u32, Vec<u8>) {
    composite_mode7_ground_rgba_with_clocks(map, palette, tick, tick, tilesets)
}

/// Flattens all map planes for Mode 7 projection using separate `palette_tick` and `tile_anim_tick` clocks.
pub fn composite_mode7_ground_rgba_with_clocks(
    map: &MapDef,
    palette: Option<&PaletteDef>,
    palette_tick: u64,
    tile_anim_tick: u64,
    tilesets: &BTreeMap<String, TileSheet>,
) -> (u32, u32, Vec<u8>) {
    let tile_px = u32::from(map.tile_size);
    let width = (u32::from(map.width) * tile_px).max(1);
    let height = (u32::from(map.height) * tile_px).max(1);

    let backdrop = palette
        .and_then(|p| p.colors.first().copied())
        .filter(|c| c.a > 0)
        .unwrap_or(Rgba8 {
            r: 24,
            g: 62,
            b: 128,
            a: 255,
        });

    let pixel_count = (width * height) as usize;
    let mut pixels = vec![backdrop; pixel_count];

    let planes =
        rasterize_map_planes_with_clocks(map, palette, palette_tick, tile_anim_tick, tilesets);
    for plane in planes {
        if plane.width != width || plane.height != height {
            continue;
        }
        for (idx, dst) in pixels.iter_mut().enumerate() {
            let off = idx * 4;
            let src = Rgba8 {
                r: plane.pixels[off],
                g: plane.pixels[off + 1],
                b: plane.pixels[off + 2],
                a: plane.pixels[off + 3],
            };
            if src.a > 0 {
                *dst = blend_pixel(*dst, src, plane.blend, 1.0);
                dst.a = 255;
            }
        }
    }

    let mut out = Vec::with_capacity(pixel_count * 4);
    for c in pixels {
        out.extend_from_slice(&[c.r, c.g, c.b, 255]);
    }
    (width, height, out)
}

/// Software reference rasterizer mirroring `mode7_plane.wgsl` for deterministic offline checks.
pub fn rasterize_mode7_frame(
    ground_rgba: &[u8],
    ground_w: u32,
    ground_h: u32,
    out_w: u32,
    out_h: u32,
    cam: &Mode7Camera,
    cfg: &Mode7Config,
) -> Vec<u8> {
    let w = out_w.max(1);
    let h = out_h.max(1);
    let gw = ground_w.max(1);
    let gh = ground_h.max(1);
    let aspect = w as f32 / h as f32;
    let mut out = vec![0u8; (w * h * 4) as usize];

    for py in 0..h {
        let v = (py as f32 + 0.5) / h as f32;
        if v <= cfg.horizon_fraction {
            let sky_t = (v / cfg.horizon_fraction.max(1e-4)).clamp(0.0, 1.0);
            let sky = lerp_rgba8(cfg.sky_top, cfg.sky_horizon, sky_t);
            for px in 0..w {
                let idx = ((py * w + px) * 4) as usize;
                out[idx..idx + 4].copy_from_slice(&sky);
            }
            continue;
        }

        for px in 0..w {
            let u = (px as f32 + 0.5) / w as f32;
            let idx = ((py * w + px) * 4) as usize;
            let Some((map_u, map_v, fog)) =
                mode7_unproject_uv(u, v, aspect, cam, cfg, gw as f32, gh as f32)
            else {
                continue;
            };

            let sampled = if (0.0..=1.0).contains(&map_u) && (0.0..=1.0).contains(&map_v) {
                let gx = ((map_u * gw as f32).floor() as i64).clamp(0, i64::from(gw - 1)) as usize;
                let gy = ((map_v * gh as f32).floor() as i64).clamp(0, i64::from(gh - 1)) as usize;
                let goff = (gy * gw as usize + gx) * 4;
                if goff + 4 <= ground_rgba.len() {
                    [
                        ground_rgba[goff],
                        ground_rgba[goff + 1],
                        ground_rgba[goff + 2],
                        255,
                    ]
                } else {
                    cfg.sky_horizon
                }
            } else {
                cfg.sky_horizon
            };

            let shaded = lerp_rgba8(sampled, cfg.sky_horizon, fog);
            out[idx..idx + 4].copy_from_slice(&shaded);
        }
    }
    out
}

fn lerp_rgba8(a: [u8; 4], b: [u8; 4], t: f32) -> [u8; 4] {
    let f = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| -> u8 {
        (f32::from(x) + (f32::from(y) - f32::from(x)) * f)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    [mix(a[0], b[0]), mix(a[1], b[1]), mix(a[2], b[2]), 255]
}

#[cfg(test)]
mod tests {
    use pendulum_schema::{BlendMode, MapKind, MapLayer, TileCell};

    use super::*;

    #[test]
    fn mode7_projection_and_unprojection_roundtrip_across_headings_and_aspects() {
        let cfg = Mode7Config::default();
        let map_w = 512.0;
        let map_h = 512.0;
        let aspects = [4.0 / 3.0, (256.0 * 8.0 / 7.0) / 224.0, 16.0 / 9.0];
        let angles: [u16; 5] = [0, 16384, 32768, 49152, 10000];

        for &aspect in &aspects {
            for &yaw_angle in &angles {
                let yaw_rad = angle_u16_to_rad(f32::from(yaw_angle));
                let craft_x = 196.0;
                let craft_y = 240.0;
                let cam = Mode7Camera::from_craft(craft_x, craft_y, yaw_rad, 44.0, &cfg);

                // Craft itself projects right onto (0.5, MODE7_CRAFT_SCREEN_V).
                let (cu, cv, dist) =
                    mode7_project_world(craft_x, craft_y, aspect, &cam, &cfg, map_w, map_h)
                        .expect("craft in front of camera");
                assert!((cu - 0.5).abs() < 1e-4, "cu={cu} aspect={aspect}");
                assert!(
                    (cv - MODE7_CRAFT_SCREEN_V).abs() < 1e-4,
                    "cv={cv} aspect={aspect}"
                );
                assert!(dist > 10.0);

                // Round-trip a grid point below the horizon back through mode7_project_world.
                for &(u, v) in &[(0.25, 0.55), (0.5, 0.72), (0.8, 0.90)] {
                    let (mu, mv, fog) = mode7_unproject_uv(u, v, aspect, &cam, &cfg, map_w, map_h)
                        .expect("below horizon");
                    assert!((0.0..=cfg.fog_strength).contains(&fog));
                    let (pu, pv, _) = mode7_project_world(
                        mu * map_w,
                        mv * map_h,
                        aspect,
                        &cam,
                        &cfg,
                        map_w,
                        map_h,
                    )
                    .expect("reproject point");
                    assert!((pu - u).abs() < 1e-3, "pu={pu} u={u}");
                    assert!((pv - v).abs() < 1e-3, "pv={pv} v={v}");
                }
            }
        }
    }

    #[test]
    fn shortest_yaw_interpolation_wraps_smoothly_across_north_boundary() {
        let mut flight = OverworldFlightState::docked_at(0, 0);
        flight.prev_yaw_angle = 65000;
        flight.yaw_angle = 500;
        let mid_rad = flight.yaw_interpolated_rad(0.5);
        // Midpoint across North (~65536/0) should sit very close to 0 or TAU, not PI (South).
        let dist_north = mid_rad.min((TAU - mid_rad).abs());
        assert!(dist_north < 0.15, "mid_rad={mid_rad} dist={dist_north}");
    }

    #[test]
    fn software_rasterizer_renders_sky_horizon_fog_and_wrap_modes() {
        let ground = [
            220, 40, 40, 255, 40, 220, 40, 255, // row 0: red, green
            40, 40, 220, 255, 220, 220, 40, 255, // row 1: blue, yellow
        ];
        let cfg_wrap = Mode7Config {
            horizon_fraction: 0.35,
            focal_length: 1.15,
            cruise_altitude_px: 2.0,
            wrap_edges: true,
            sky_top: [10, 20, 80, 255],
            sky_horizon: [180, 210, 240, 255],
            fog_strength: 0.7,
            ..Mode7Config::default()
        };
        let cam = Mode7Camera::from_craft(1.0, 1.0, 0.0, 2.0, &cfg_wrap);
        let frame_wrap = rasterize_mode7_frame(&ground, 2, 2, 16, 16, &cam, &cfg_wrap);
        assert_eq!(frame_wrap.len(), 16 * 16 * 4);
        // Top scanline is sky gradient near sky_top.
        assert!(frame_wrap[2] > frame_wrap[0]);
        // Scanline just below horizon has stronger fog toward sky_horizon than bottom scanline.
        let near_horizon = &frame_wrap[(6 * 16 + 8) * 4..(6 * 16 + 8) * 4 + 4];
        assert!(near_horizon[2] > 90, "fogged horizon={near_horizon:?}");

        let cfg_nowrap = Mode7Config {
            wrap_edges: false,
            ..cfg_wrap
        };
        let far_cam = Mode7Camera {
            x_px: 500.0,
            y_px: 500.0,
            yaw_rad: 0.0,
            altitude_px: 2.0,
        };
        let frame_nowrap = rasterize_mode7_frame(&ground, 2, 2, 8, 8, &far_cam, &cfg_nowrap);
        // Bottom row far outside 2x2 non-wrapping map must fall back to sky_horizon.
        let bottom = &frame_nowrap[(7 * 8 + 4) * 4..(7 * 8 + 4) * 4 + 4];
        assert_eq!(bottom, &cfg_nowrap.sky_horizon);
    }

    #[test]
    fn composites_opaque_ground_buffer_from_map_layers() {
        let pal = PaletteDef {
            id: "ow".to_string(),
            colors: vec![
                Rgba8 {
                    r: 12,
                    g: 36,
                    b: 96,
                    a: 255,
                },
                Rgba8 {
                    r: 80,
                    g: 170,
                    b: 90,
                    a: 255,
                },
            ],
            cycles: Vec::new(),
            keyframes: Vec::new(),
            reset_on_map_enter: false,
        };
        let map = MapDef {
            id: "ow_test".to_string(),
            name: "OW".to_string(),
            width: 2,
            height: 2,
            tile_size: 4,
            bottom_blank_rows: 0,
            kind: MapKind::Overworld,
            era: None,
            mode7: Some(Mode7Config::default()),
            wind_hazard: None,
            hdma: None,
            tileset: None,
            palette: Some("ow".to_string()),
            music: None,
            script: None,
            tile_animations: Vec::new(),
            tile_copy: None,
            layers: vec![MapLayer {
                name: "base".to_string(),
                z_order: 0,
                tileset: None,
                tileset_bpp: None,
                blend: BlendMode::Normal,
                opacity: 1.0,
                parallax_x: 1.0,
                parallax_y: 1.0,
                overlay: None,
                tiles: vec![
                    TileCell::default(),
                    TileCell {
                        tile: 1,
                        ..TileCell::default()
                    },
                    TileCell::default(),
                    TileCell::default(),
                ],
            }],
            collision: vec![false; 4],
            spawns: Vec::new(),
            exits: Vec::new(),
            actors: Vec::new(),
        };
        let (w, h, rgba) = composite_mode7_ground_rgba(&map, Some(&pal), 0, &BTreeMap::new());
        assert_eq!((w, h), (8, 8));
        assert_eq!(rgba.len(), 8 * 8 * 4);
        assert_eq!(&rgba[0..4], &[12, 36, 96, 255]);
        // Top-right tile (x=4, y=0) uses color index 1.
        let land_off = 4 * 4;
        assert_eq!(&rgba[land_off..land_off + 4], &[80, 170, 90, 255]);
    }
}
