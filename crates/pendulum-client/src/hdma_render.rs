use bevy::asset::{AssetPath, embedded_asset, embedded_path};
use bevy::camera::ScalingMode;
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, ShaderType};
use bevy::shader::ShaderRef;
use bevy::sprite_render::{AlphaMode2d, Material2d, Material2dPlugin};
use pendulum_schema::{HdmaEffectConfig, HdmaPreset};

use crate::world::{MainCamera, SimResource, WorldSyncSet};

const HDMA_OVERLAY_Z: f32 = 18.0;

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
    let (logical_w, logical_h) = match projection {
        Projection::Orthographic(ortho) => match ortho.scaling_mode {
            ScalingMode::Fixed { width, height } => (width.max(1.0), height.max(1.0)),
            _ => (256.0, 224.0),
        },
        _ => (256.0, 224.0),
    };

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
}
