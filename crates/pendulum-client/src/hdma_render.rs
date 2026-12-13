use bevy::asset::{AssetPath, embedded_asset, embedded_path};
use bevy::camera::ScalingMode;
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, ShaderType};
use bevy::shader::ShaderRef;
use bevy::sprite_render::{AlphaMode2d, Material2d, Material2dPlugin};
use pendulum_core::{SNES_SCANLINES, sample_hdma_table};
use pendulum_schema::{HdmaEffectConfig, HdmaPreset};

use crate::world::{MainCamera, SimResource, WorldSyncSet};

const HDMA_OVERLAY_Z: f32 = 18.0;
pub(crate) const HDMA_SCANLINE_PACKED_LEN: usize = SNES_SCANLINES / 4;

#[derive(ShaderType, Clone, Copy, Debug, PartialEq)]
pub(crate) struct PpuPlaneHdmaUniform {
    // x: plane_w_px, y: plane_h_px, z: plane_top_world_y, w: cam_top_world_y
    pub(crate) plane_viewport: Vec4,
    // x: logical_h_px, y: hdma_active (> 0.5), z: indexed_palette (> 0.5), w: unused
    pub(crate) camera_window: Vec4,
    // Packed 224 SNES scanline horizontal scroll offsets in pixels (4 per vec4).
    pub(crate) scanline_scroll_px: [Vec4; HDMA_SCANLINE_PACKED_LEN],
}

impl Default for PpuPlaneHdmaUniform {
    fn default() -> Self {
        Self {
            plane_viewport: Vec4::ZERO,
            camera_window: Vec4::new(224.0, 0.0, 0.0, 0.0),
            scanline_scroll_px: [Vec4::ZERO; HDMA_SCANLINE_PACKED_LEN],
        }
    }
}

#[derive(ShaderType, Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct HdmaScanlineUniform {
    pub(crate) mode_wave: Vec4,
    pub(crate) time_tint_window: Vec4,
    pub(crate) top_tint: Vec4,
    pub(crate) bottom_tint: Vec4,
}

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
struct HdmaScanlineMaterial {
    #[uniform(0)]
    params: HdmaScanlineUniform,
}

impl Material2d for HdmaScanlineMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Path(
            AssetPath::from_path_buf(embedded_path!("hdma_scanline.wgsl")).with_source("embedded"),
        )
    }

    fn alpha_mode(&self) -> AlphaMode2d {
        AlphaMode2d::Blend
    }
}

#[derive(Component)]
struct HdmaOverlayEntity;

#[derive(Resource, Default)]
struct HdmaRenderState {
    material: Option<Handle<HdmaScanlineMaterial>>,
}

pub fn plugin(app: &mut App) {
    embedded_asset!(app, "hdma_scanline.wgsl");

    app.add_plugins(Material2dPlugin::<HdmaScanlineMaterial>::default())
        .init_resource::<HdmaRenderState>()
        .add_systems(Startup, setup_hdma_overlay)
        .add_systems(Update, sync_hdma_overlay.after(WorldSyncSet));
}

pub(crate) fn pack_hdma_scanline_scrolls(
    cfg: &HdmaEffectConfig,
    tick: u64,
) -> ([Vec4; HDMA_SCANLINE_PACKED_LEN], bool) {
    debug_assert_eq!(SNES_SCANLINES, 224);
    let table = sample_hdma_table(cfg, tick);
    let mut packed = [Vec4::ZERO; HDMA_SCANLINE_PACKED_LEN];
    let mut has_nonzero_scroll = false;
    for (idx, sample) in table.iter().enumerate() {
        if sample.scroll_x_px.abs() > 1e-4 {
            has_nonzero_scroll = true;
        }
        let vec = &mut packed[idx / 4];
        match idx % 4 {
            0 => vec.x = sample.scroll_x_px,
            1 => vec.y = sample.scroll_x_px,
            2 => vec.z = sample.scroll_x_px,
            _ => vec.w = sample.scroll_x_px,
        }
    }
    (packed, has_nonzero_scroll)
}

pub(crate) fn build_plane_hdma_uniform(
    plane_w: f32,
    plane_h: f32,
    plane_center_y: f32,
    cam_center_y: f32,
    logical_h: f32,
    packed_scrolls: Option<&[Vec4; HDMA_SCANLINE_PACKED_LEN]>,
    indexed_palette: bool,
) -> PpuPlaneHdmaUniform {
    let lh = logical_h.max(1.0);
    let plane_top_y = plane_center_y + plane_h * 0.5;
    let cam_top_y = cam_center_y + lh * 0.5;
    let (scrolls, active) = match packed_scrolls {
        Some(buf) => (*buf, 1.0),
        None => ([Vec4::ZERO; HDMA_SCANLINE_PACKED_LEN], 0.0),
    };
    PpuPlaneHdmaUniform {
        plane_viewport: Vec4::new(plane_w.max(1.0), plane_h.max(1.0), plane_top_y, cam_top_y),
        camera_window: Vec4::new(lh, active, if indexed_palette { 1.0 } else { 0.0 }, 0.0),
        scanline_scroll_px: scrolls,
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn apply_plane_hdma_uv(uv: Vec2, hdma: &PpuPlaneHdmaUniform) -> Vec2 {
    if hdma.camera_window.y <= 0.5 {
        return uv;
    }
    let plane_w = hdma.plane_viewport.x.max(1.0);
    let plane_h = hdma.plane_viewport.y.max(1.0);
    let plane_top_y = hdma.plane_viewport.z;
    let cam_top_y = hdma.plane_viewport.w;
    let logical_h = hdma.camera_window.x.max(1.0);

    let world_y = plane_top_y - uv.y * plane_h;
    let screen_v = ((cam_top_y - world_y) / logical_h).clamp(0.0, 0.999_999);
    let line = ((screen_v * SNES_SCANLINES as f32).floor() as usize).min(SNES_SCANLINES - 1);
    let scroll_x_px = hdma.scanline_scroll_px[line / 4][line % 4];
    Vec2::new((uv.x + scroll_x_px / plane_w).clamp(0.0, 1.0), uv.y)
}

pub(crate) fn camera_logical_size(projection: &Projection) -> (f32, f32) {
    match projection {
        Projection::Orthographic(ortho) => match ortho.scaling_mode {
            ScalingMode::Fixed { width, height } => (width.max(1.0), height.max(1.0)),
            _ => (256.0, 224.0),
        },
        _ => (256.0, 224.0),
    }
}

pub(crate) fn build_hdma_uniform(cfg: &HdmaEffectConfig, tick: u64) -> HdmaScanlineUniform {
    let mode = match cfg.preset {
        HdmaPreset::None => 0.0,
        HdmaPreset::WaterShimmer => 1.0,
        HdmaPreset::HeatWave => 2.0,
        HdmaPreset::VerticalGradient => 3.0,
        HdmaPreset::SpotlightWindow => 4.0,
    };
    let to_linear_vec4 = |[r, g, b, a]: [u8; 4]| Color::srgba_u8(r, g, b, a).to_linear().to_vec4();
    HdmaScanlineUniform {
        mode_wave: Vec4::new(
            mode,
            cfg.wave_amplitude_px,
            cfg.wave_frequency,
            cfg.wave_speed,
        ),
        time_tint_window: Vec4::new(
            tick as f32 / 60.0,
            cfg.tint_strength,
            cfg.window_radius,
            cfg.window_softness,
        ),
        top_tint: to_linear_vec4(cfg.top_tint),
        bottom_tint: to_linear_vec4(cfg.bottom_tint),
    }
}

fn setup_hdma_overlay(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<HdmaScanlineMaterial>>,
    mut state: ResMut<HdmaRenderState>,
) {
    let mat_handle = materials.add(HdmaScanlineMaterial {
        params: HdmaScanlineUniform::default(),
    });
    state.material = Some(mat_handle.clone());
    commands.spawn((
        HdmaOverlayEntity,
        Mesh2d(meshes.add(Rectangle::new(1.0, 1.0))),
        MeshMaterial2d(mat_handle),
        Transform::from_xyz(0.0, 0.0, HDMA_OVERLAY_Z),
        Visibility::Hidden,
    ));
}

type HdmaCameraQuery<'w, 's> = Query<
    'w,
    's,
    (&'static Projection, &'static Transform),
    (With<MainCamera>, Without<HdmaOverlayEntity>),
>;
type HdmaOverlayQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Transform, &'static mut Visibility),
    (With<HdmaOverlayEntity>, Without<MainCamera>),
>;

fn sync_hdma_overlay(
    sim_res: Res<SimResource>,
    state: Res<HdmaRenderState>,
    mut materials: ResMut<Assets<HdmaScanlineMaterial>>,
    camera_q: HdmaCameraQuery,
    mut overlay_q: HdmaOverlayQuery,
) {
    let Ok((mut tf, mut vis)) = overlay_q.single_mut() else {
        return;
    };
    let Some(cfg) = (!sim_res.sim.is_mode7_active())
        .then(|| sim_res.sim.active_hdma())
        .flatten()
        .filter(|cfg| cfg.preset != HdmaPreset::None)
    else {
        *vis = Visibility::Hidden;
        return;
    };

    let Ok((projection, cam_tf)) = camera_q.single() else {
        return;
    };
    let (logical_w, logical_h) = camera_logical_size(projection);

    if let Some(mat_handle) = &state.material
        && let Some(mut mat) = materials.get_mut(mat_handle)
    {
        mat.params = build_hdma_uniform(cfg, sim_res.sim.tick_count());
    }

    tf.translation = Vec3::new(cam_tf.translation.x, cam_tf.translation.y, HDMA_OVERLAY_Z);
    tf.scale = Vec3::new(logical_w, logical_h, 1.0);
    *vis = Visibility::Inherited;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_hdma_uniform_packs_all_presets_and_linear_tints() {
        let presets = [
            (HdmaPreset::None, 0.0),
            (HdmaPreset::WaterShimmer, 1.0),
            (HdmaPreset::HeatWave, 2.0),
            (HdmaPreset::VerticalGradient, 3.0),
            (HdmaPreset::SpotlightWindow, 4.0),
        ];

        for (preset, expected_code) in presets {
            let cfg = HdmaEffectConfig {
                preset,
                wave_amplitude_px: 3.5,
                wave_frequency: 5.0,
                wave_speed: 2.25,
                top_tint: [255, 64, 32, 255],
                bottom_tint: [16, 128, 255, 255],
                tint_strength: 0.42,
                window_radius: 0.25,
                window_softness: 0.15,
            };
            let u0 = build_hdma_uniform(&cfg, 0);
            let u60 = build_hdma_uniform(&cfg, 60);
            assert_eq!(u0.mode_wave.x, expected_code);
            assert_eq!(u0.mode_wave.y, 3.5);
            assert_eq!(u0.mode_wave.z, 5.0);
            assert_eq!(u0.mode_wave.w, 2.25);
            assert_eq!(u0.time_tint_window.x, 0.0);
            assert!((u60.time_tint_window.x - 1.0).abs() < 1e-6);
            assert!((u0.time_tint_window.y - 0.42).abs() < 1e-6);
            assert!((u0.time_tint_window.z - 0.25).abs() < 1e-6);
            assert!((u0.time_tint_window.w - 0.15).abs() < 1e-6);
            assert!(u0.top_tint.x > u0.top_tint.z);
            assert!(u0.bottom_tint.z > u0.bottom_tint.x);
        }
    }

    #[test]
    fn world_plane_hdma_packs_and_offsets_scanlines_for_wave_presets() {
        for wave_preset in [HdmaPreset::WaterShimmer, HdmaPreset::HeatWave] {
            let cfg = HdmaEffectConfig {
                preset: wave_preset,
                wave_amplitude_px: 4.0,
                wave_frequency: 4.0,
                wave_speed: 2.0,
                ..HdmaEffectConfig::default()
            };
            let (packed0, active0) = pack_hdma_scanline_scrolls(&cfg, 0);
            let (packed30, active30) = pack_hdma_scanline_scrolls(&cfg, 30);
            assert!(
                active0 && active30,
                "expected active scanline scroll for {wave_preset:?}"
            );
            let table0 = sample_hdma_table(&cfg, 0);
            for (line, sample) in table0.iter().enumerate() {
                assert!((packed0[line / 4][line % 4] - sample.scroll_x_px).abs() < 1e-6);
            }

            let plane_w = 512.0;
            let plane_h = 224.0;
            let uniform0 = build_plane_hdma_uniform(
                plane_w,
                plane_h,
                112.0,
                112.0,
                224.0,
                Some(&packed0),
                false,
            );
            let uniform30 = build_plane_hdma_uniform(
                plane_w,
                plane_h,
                112.0,
                112.0,
                224.0,
                Some(&packed30),
                false,
            );

            let shifted_a = apply_plane_hdma_uv(Vec2::new(0.5, 0.25), &uniform0);
            let expected_line = ((0.25f32 * 224.0).floor() as usize).min(223);
            assert!(
                (shifted_a.x - (0.5 + table0[expected_line].scroll_x_px / plane_w)).abs() < 1e-6
            );
            assert_eq!(shifted_a.y, 0.25);

            let shifted_tick30 = apply_plane_hdma_uv(Vec2::new(0.5, 0.25), &uniform30);
            assert_ne!(shifted_a.x, shifted_tick30.x);
        }

        for non_wave in [
            HdmaPreset::None,
            HdmaPreset::VerticalGradient,
            HdmaPreset::SpotlightWindow,
        ] {
            let cfg = HdmaEffectConfig {
                preset: non_wave,
                ..HdmaEffectConfig::default()
            };
            let (_, active) = pack_hdma_scanline_scrolls(&cfg, 0);
            assert!(!active, "expected no scanline scroll for {non_wave:?}");
            let uniform = build_plane_hdma_uniform(512.0, 224.0, 112.0, 112.0, 224.0, None, false);
            assert_eq!(
                apply_plane_hdma_uv(Vec2::new(0.5, 0.25), &uniform),
                Vec2::new(0.5, 0.25)
            );
        }
    }

    #[test]
    fn plane_hdma_scanlines_stay_aligned_with_shifted_camera_and_parallax_plane() {
        let mut packed = [Vec4::ZERO; HDMA_SCANLINE_PACKED_LEN];
        for line in 0..SNES_SCANLINES {
            packed[line / 4][line % 4] = line as f32;
        }

        let plane_w = 512.0;
        let plane_h = 256.0;
        let logical_h = 224.0;
        let cam_center_unshifted = 144.0;
        let cam_center_shifted = cam_center_unshifted - crate::world::PPU_BG_SCANLINE_OFFSET_PX;
        let cam_top_shifted = cam_center_shifted + logical_h * 0.5;

        // Check both standard (parallax_y = 1.0 -> center 128) and parallax (0.5 -> center 136).
        for plane_center_y in [128.0_f32, 136.0_f32] {
            let plane_top_y = plane_center_y + plane_h * 0.5;
            let aligned = build_plane_hdma_uniform(
                plane_w,
                plane_h,
                plane_center_y,
                cam_center_shifted,
                logical_h,
                Some(&packed),
                false,
            );
            for screen_row in [0usize, 1, 56, 112, 222, 223] {
                let world_y = cam_top_shifted - (screen_row as f32 + 0.5);
                let uv_y = (plane_top_y - world_y) / plane_h;
                let out = apply_plane_hdma_uv(Vec2::new(0.25, uv_y), &aligned);
                let decoded_line = (out.x - 0.25) * plane_w;
                assert!(
                    (decoded_line - screen_row as f32).abs() < 1e-4,
                    "plane_center_y={plane_center_y}: row {screen_row} sampled line {decoded_line}"
                );
            }

            // Negative control: feeding unshifted camera center drifts screen row 0 onto line 1.
            let misaligned = build_plane_hdma_uniform(
                plane_w,
                plane_h,
                plane_center_y,
                cam_center_unshifted,
                logical_h,
                Some(&packed),
                false,
            );
            let row0_world_y = cam_top_shifted - 0.5;
            let row0_uv_y = (plane_top_y - row0_world_y) / plane_h;
            let drifted = apply_plane_hdma_uv(Vec2::new(0.25, row0_uv_y), &misaligned);
            let drifted_line = (drifted.x - 0.25) * plane_w;
            assert!((drifted_line - 1.0).abs() < 1e-4);
        }
    }
}
