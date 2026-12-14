use bevy::asset::{AssetPath, embedded_asset, embedded_path};
use bevy::camera::visibility::RenderLayers;
use bevy::camera::{RenderTarget, ScalingMode};
use bevy::image::ImageSampler;
use bevy::mesh::MeshVertexBufferLayoutRef;
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, Extent3d, RenderPipelineDescriptor, ShaderType, SpecializedMeshPipelineError,
    TextureFormat,
};
use bevy::shader::ShaderRef;
use bevy::sprite_render::{
    AlphaMode2d, Material2d, Material2dKey, Material2dPipeline, Material2dPlugin,
};
use pendulum_core::viewport::{SNES_LOGICAL_HEIGHT, SNES_LOGICAL_WIDTH};
use pendulum_core::{OverlayPriorityLane, PpuPlaneFormat, eval_overlay_scroll_px};
use pendulum_schema::BlendMode;

use crate::crt_overlay::{
    CrtPostMaterial, PostProcessState, PostProcessSyncSet, SceneRenderTarget, WORLD_RENDER_LAYER,
};
use crate::hdma_render::camera_logical_size;
use crate::ppu_material::{
    GpuColorMathOp, blend_state_for_mode, palette_lut_to_bevy_image, rgba_to_bevy_image,
};
use crate::ppu_render::{PpuRenderState, PpuSyncSet};
use crate::world::{MainCamera, SimResource, WorldSyncSet, ppu_scanline_offset_px};

const OVERLAY_POST_LAYER_BASE: usize = 3;
const OVERLAY_POST_CAMERA_ORDER_BASE: isize = 1;
const MAX_POST_OVERLAY_STAGES: usize = 8;

const WORLD_Z_BEHIND_LOW_BG: f32 = -5.0;
const WORLD_Z_LOW_BG: f32 = 9.5;
const WORLD_Z_HIGH_BG: f32 = 19.5;

/// Packed GPU uniforms driving `ppu_overlay_world.wgsl` and `ppu_overlay_post.wgsl`.
#[derive(ShaderType, Clone, Copy, Debug, PartialEq)]
pub(crate) struct PpuOverlayUniform {
    /// `x: logical_w_px, y: logical_h_px, z: tex_w_px, w: tex_h_px`
    pub(crate) dims: Vec4,
    /// `x: scroll_x_px, y: scroll_y_px, z: scanline_offset_px, w: wrap (> 0.5)`
    pub(crate) scroll: Vec4,
    /// `x: indexed_palette (> 0.5), y: blend_mode (0..=4), z: opacity, w: 0.0`
    pub(crate) mode: Vec4,
}

impl Default for PpuOverlayUniform {
    fn default() -> Self {
        Self {
            dims: Vec4::new(
                SNES_LOGICAL_WIDTH as f32,
                SNES_LOGICAL_HEIGHT as f32,
                1.0,
                1.0,
            ),
            scroll: Vec4::ZERO,
            mode: Vec4::new(0.0, 0.0, 1.0, 0.0),
        }
    }
}

pub(crate) fn blend_mode_code(mode: BlendMode) -> f32 {
    match mode {
        BlendMode::Normal => 0.0,
        BlendMode::Additive => 1.0,
        BlendMode::Subtractive => 2.0,
        BlendMode::AlphaHalf => 3.0,
        BlendMode::Additive5Bit => 4.0,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_overlay_uniform(
    logical_size: (f32, f32),
    tex_size: (u32, u32),
    scroll_px: (i32, i32),
    scanline_offset_px: f32,
    wrap: bool,
    format: PpuPlaneFormat,
    blend: BlendMode,
    opacity: f32,
) -> PpuOverlayUniform {
    PpuOverlayUniform {
        dims: Vec4::new(
            logical_size.0.max(1.0),
            logical_size.1.max(1.0),
            tex_size.0.max(1) as f32,
            tex_size.1.max(1) as f32,
        ),
        scroll: Vec4::new(
            scroll_px.0 as f32,
            scroll_px.1 as f32,
            scanline_offset_px,
            if wrap { 1.0 } else { 0.0 },
        ),
        mode: Vec4::new(
            if format == PpuPlaneFormat::IndexedPalette8 {
                1.0
            } else {
                0.0
            },
            blend_mode_code(blend),
            opacity.clamp(0.0, 1.0),
            0.0,
        ),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PpuOverlayWorldKey {
    op: GpuColorMathOp,
}

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
#[bind_group_data(PpuOverlayWorldKey)]
pub(crate) struct PpuOverlayWorldMaterial {
    #[texture(0)]
    pub(crate) overlay_texture: Handle<Image>,
    #[texture(1)]
    pub(crate) palette_lut: Handle<Image>,
    #[uniform(2)]
    pub(crate) params: PpuOverlayUniform,
    pub(crate) blend: BlendMode,
}

impl From<&PpuOverlayWorldMaterial> for PpuOverlayWorldKey {
    fn from(material: &PpuOverlayWorldMaterial) -> Self {
        Self {
            op: GpuColorMathOp::from(material.blend),
        }
    }
}

impl Material2d for PpuOverlayWorldMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Path(
            AssetPath::from_path_buf(embedded_path!("ppu_overlay_world.wgsl"))
                .with_source("embedded"),
        )
    }

    fn alpha_mode(&self) -> AlphaMode2d {
        AlphaMode2d::Blend
    }

    fn specialize(
        _pipeline: &Material2dPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        _layout: &MeshVertexBufferLayoutRef,
        key: Material2dKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        let blend_mode = match key.bind_group_data.op {
            GpuColorMathOp::Blend => BlendMode::Normal,
            GpuColorMathOp::Additive => BlendMode::Additive,
            GpuColorMathOp::Subtractive => BlendMode::Subtractive,
        };
        if let Some(fragment) = &mut descriptor.fragment {
            for target in fragment.targets.iter_mut().flatten() {
                target.blend = Some(blend_state_for_mode(blend_mode));
            }
        }
        Ok(())
    }
}

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
pub(crate) struct PpuOverlayPostMaterial {
    #[texture(0)]
    pub(crate) scene_texture: Handle<Image>,
    #[texture(1)]
    pub(crate) overlay_texture: Handle<Image>,
    #[texture(2)]
    pub(crate) palette_lut: Handle<Image>,
    #[uniform(3)]
    pub(crate) params: PpuOverlayUniform,
}

impl Material2d for PpuOverlayPostMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Path(
            AssetPath::from_path_buf(embedded_path!("ppu_overlay_post.wgsl"))
                .with_source("embedded"),
        )
    }

    fn alpha_mode(&self) -> AlphaMode2d {
        AlphaMode2d::Opaque
    }
}

#[derive(Component)]
struct WorldOverlayQuad;

#[derive(Component)]
struct OverlayPostCamera;

#[derive(Component)]
struct OverlayPostQuad;

struct SpawnedWorldOverlayQuad {
    entity: Entity,
    plane_index: usize,
    z: f32,
    material: Handle<PpuOverlayWorldMaterial>,
}

struct OverlayPostStage {
    target_image: Handle<Image>,
    width: u32,
    height: u32,
    camera_entity: Entity,
    material: Handle<PpuOverlayPostMaterial>,
}

#[derive(Resource, Default)]
pub(crate) struct OverlayPostState {
    unit_quad_mesh: Option<Handle<Mesh>>,
    fullscreen_quad_mesh: Option<Handle<Mesh>>,
    fallback_texture: Option<Handle<Image>>,
    fallback_lut: Option<Handle<Image>>,
    world_quads: Vec<SpawnedWorldOverlayQuad>,
    post_stages: Vec<OverlayPostStage>,
    synced_overlay_revision: Option<u64>,
    pub(crate) active_post_stage_count: usize,
}

impl OverlayPostState {
    pub(crate) fn active_target_images(&self) -> impl Iterator<Item = &Handle<Image>> {
        let count = self
            .active_post_stage_count
            .max(1)
            .min(self.post_stages.len());
        self.post_stages
            .iter()
            .take(count)
            .map(|stage| &stage.target_image)
    }
}

fn world_z_for_lane(lane: OverlayPriorityLane) -> Option<f32> {
    match lane {
        OverlayPriorityLane::BehindLowBg => Some(WORLD_Z_BEHIND_LOW_BG),
        OverlayPriorityLane::LowBg => Some(WORLD_Z_LOW_BG),
        OverlayPriorityLane::HighBg => Some(WORLD_Z_HIGH_BG),
        OverlayPriorityLane::AboveObjAndHighBg => None,
    }
}

fn new_overlay_target_image(width: u32, height: u32) -> Image {
    let mut rt_image = Image::new_target_texture(
        width.max(1),
        height.max(1),
        TextureFormat::Rgba8UnormSrgb,
        None,
    );
    rt_image.sampler = ImageSampler::linear();
    rt_image
}

#[allow(clippy::too_many_arguments)]
fn spawn_post_stage(
    commands: &mut Commands,
    images: &mut Assets<Image>,
    post_materials: &mut Assets<PpuOverlayPostMaterial>,
    fullscreen_quad_mesh: Handle<Mesh>,
    scene_texture: Handle<Image>,
    overlay_texture: Handle<Image>,
    palette_lut: Handle<Image>,
    width: u32,
    height: u32,
    stage_idx: usize,
) -> OverlayPostStage {
    let target_image = images.add(new_overlay_target_image(width, height));
    let material = post_materials.add(PpuOverlayPostMaterial {
        scene_texture,
        overlay_texture,
        palette_lut,
        params: PpuOverlayUniform::default(),
    });
    let render_layer = RenderLayers::layer(OVERLAY_POST_LAYER_BASE + stage_idx);
    let camera_entity = commands
        .spawn((
            OverlayPostCamera,
            Camera2d,
            Camera {
                order: OVERLAY_POST_CAMERA_ORDER_BASE + stage_idx as isize,
                is_active: false,
                ..default()
            },
            RenderTarget::Image(target_image.clone().into()),
            render_layer.clone(),
            Projection::Orthographic(OrthographicProjection {
                scaling_mode: ScalingMode::Fixed {
                    width: 2.0,
                    height: 2.0,
                },
                ..OrthographicProjection::default_2d()
            }),
        ))
        .id();
    commands.spawn((
        OverlayPostQuad,
        Mesh2d(fullscreen_quad_mesh),
        MeshMaterial2d(material.clone()),
        Transform::from_xyz(0.0, 0.0, 0.0),
        render_layer,
    ));
    OverlayPostStage {
        target_image,
        width: width.max(1),
        height: height.max(1),
        camera_entity,
        material,
    }
}

pub fn plugin(app: &mut App) {
    embedded_asset!(app, "ppu_overlay_world.wgsl");
    embedded_asset!(app, "ppu_overlay_post.wgsl");

    app.add_plugins((
        Material2dPlugin::<PpuOverlayWorldMaterial>::default(),
        Material2dPlugin::<PpuOverlayPostMaterial>::default(),
    ))
    .init_resource::<OverlayPostState>()
    .add_systems(Startup, setup_overlay_post_stage)
    .add_systems(
        Update,
        sync_overlay_render
            .after(WorldSyncSet)
            .after(PpuSyncSet)
            .after(PostProcessSyncSet),
    );
}

fn setup_overlay_post_stage(
    mut commands: Commands,
    scene_rt: Option<Res<SceneRenderTarget>>,
    mut images: ResMut<Assets<Image>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut post_materials: ResMut<Assets<PpuOverlayPostMaterial>>,
    mut state: ResMut<OverlayPostState>,
) {
    let unit_mesh = meshes.add(Rectangle::new(1.0, 1.0));
    let full_mesh = meshes.add(Rectangle::new(2.0, 2.0));
    let fallback_tex = images.add(rgba_to_bevy_image(1, 1, vec![0, 0, 0, 0]));
    let fallback_lut = images.add(palette_lut_to_bevy_image(vec![0u8; 256 * 4]));

    state.unit_quad_mesh = Some(unit_mesh);
    state.fullscreen_quad_mesh = Some(full_mesh.clone());
    state.fallback_texture = Some(fallback_tex.clone());
    state.fallback_lut = Some(fallback_lut.clone());

    if let Some(rt) = scene_rt {
        let stage = spawn_post_stage(
            &mut commands,
            &mut images,
            &mut post_materials,
            full_mesh,
            rt.image.clone(),
            fallback_tex,
            fallback_lut,
            rt.width,
            rt.height,
            0,
        );
        state.post_stages.push(stage);
    }
}

type OverlayMainCameraQuery<'w, 's> = Query<
    'w,
    's,
    (&'static Projection, &'static Transform),
    (With<MainCamera>, Without<WorldOverlayQuad>),
>;
type WorldOverlayQuadQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Transform, &'static mut Visibility),
    (With<WorldOverlayQuad>, Without<MainCamera>),
>;
type OverlayPostCameraQuery<'w, 's> =
    Query<'w, 's, &'static mut Camera, (With<OverlayPostCamera>, Without<MainCamera>)>;

#[allow(clippy::too_many_arguments)]
fn sync_overlay_render(
    mut commands: Commands,
    sim_res: Res<SimResource>,
    ppu_state: Res<PpuRenderState>,
    scene_rt: Option<Res<SceneRenderTarget>>,
    post_state: Option<Res<PostProcessState>>,
    mut state: ResMut<OverlayPostState>,
    mut images: ResMut<Assets<Image>>,
    mut world_materials: ResMut<Assets<PpuOverlayWorldMaterial>>,
    mut post_materials: ResMut<Assets<PpuOverlayPostMaterial>>,
    mut crt_materials: Option<ResMut<Assets<CrtPostMaterial>>>,
    main_cam_q: OverlayMainCameraQuery,
    mut world_quad_q: WorldOverlayQuadQuery,
    mut post_cam_q: OverlayPostCameraQuery,
) {
    let map = sim_res.sim.current_map();
    let hide_for_mode7 = sim_res.sim.is_mode7_active();
    let scanline_offset = ppu_scanline_offset_px(hide_for_mode7);
    let map_h_px = f32::from(map.height) * f32::from(map.tile_size);

    let (logical_w, logical_h, cam_x, cam_y, cam_tl) = main_cam_q
        .single()
        .ok()
        .map(|(proj, tf)| {
            let (lw, lh) = camera_logical_size(proj);
            let cam_center_y_top_down = map_h_px - (tf.translation.y + scanline_offset);
            let tl = (
                (tf.translation.x - lw * 0.5).round() as i32,
                (cam_center_y_top_down - lh * 0.5).round() as i32,
            );
            (lw, lh, tf.translation.x, tf.translation.y, tl)
        })
        .unwrap_or_else(|| {
            let lw = scene_rt
                .as_deref()
                .map_or(SNES_LOGICAL_WIDTH as f32, |rt| rt.width as f32);
            let lh = scene_rt
                .as_deref()
                .map_or(SNES_LOGICAL_HEIGHT as f32, |rt| rt.height as f32);
            let tl = sim_res.sim.logical_camera_top_left_px();
            let cx = tl.0 as f32 + lw * 0.5;
            let cy = map_h_px - (tl.1 as f32 + lh * 0.5) - scanline_offset;
            (lw, lh, cx, cy, tl)
        });

    let Some(lut_handle) = ppu_state
        .palette_lut_image
        .clone()
        .or_else(|| state.fallback_lut.clone())
    else {
        return;
    };

    let cam_delta = sim_res.sim.overlay_cam_delta_px();
    let map_tick = sim_res.sim.map_tick_count();
    let sim_tick = sim_res.sim.tick_count();

    if state.synced_overlay_revision != Some(ppu_state.overlay_revision) {
        for old in state.world_quads.drain(..) {
            commands.entity(old.entity).despawn();
        }
        if let Some(unit_mesh) = state.unit_quad_mesh.clone() {
            for (plane_index, plane) in ppu_state.overlay_planes.iter().enumerate() {
                let Some(base_z) = world_z_for_lane(plane.lane) else {
                    continue;
                };
                let z = base_z + (plane_index as f32) * 0.001;
                let scroll_px = eval_overlay_scroll_px(
                    &plane.spec,
                    map.tile_size,
                    cam_tl,
                    cam_delta,
                    map_tick,
                    sim_tick,
                );
                let material = world_materials.add(PpuOverlayWorldMaterial {
                    overlay_texture: plane.image.clone(),
                    palette_lut: lut_handle.clone(),
                    params: build_overlay_uniform(
                        (logical_w, logical_h),
                        (plane.width, plane.height),
                        scroll_px,
                        scanline_offset,
                        plane.spec.wrap,
                        plane.format,
                        plane.blend,
                        plane.opacity,
                    ),
                    blend: plane.blend,
                });
                let entity = commands
                    .spawn((
                        WorldOverlayQuad,
                        Mesh2d(unit_mesh.clone()),
                        MeshMaterial2d(material.clone()),
                        Transform::from_xyz(cam_x, cam_y, z)
                            .with_scale(Vec3::new(logical_w, logical_h, 1.0)),
                        RenderLayers::layer(WORLD_RENDER_LAYER),
                        if hide_for_mode7 {
                            Visibility::Hidden
                        } else {
                            Visibility::Inherited
                        },
                    ))
                    .id();
                state.world_quads.push(SpawnedWorldOverlayQuad {
                    entity,
                    plane_index,
                    z,
                    material,
                });
            }
        }
        state.synced_overlay_revision = Some(ppu_state.overlay_revision);
    }

    for quad in &state.world_quads {
        if let Ok((mut tf, mut vis)) = world_quad_q.get_mut(quad.entity) {
            tf.translation = Vec3::new(cam_x, cam_y, quad.z);
            tf.scale = Vec3::new(logical_w, logical_h, 1.0);
            *vis = if hide_for_mode7 {
                Visibility::Hidden
            } else {
                Visibility::Inherited
            };
        }
        if let Some(plane) = ppu_state.overlay_planes.get(quad.plane_index)
            && let Some(mut mat) = world_materials.get_mut(&quad.material)
        {
            let scroll_px = eval_overlay_scroll_px(
                &plane.spec,
                map.tile_size,
                cam_tl,
                cam_delta,
                map_tick,
                sim_tick,
            );
            mat.overlay_texture = plane.image.clone();
            mat.palette_lut = lut_handle.clone();
            mat.params = build_overlay_uniform(
                (logical_w, logical_h),
                (plane.width, plane.height),
                scroll_px,
                scanline_offset,
                plane.spec.wrap,
                plane.format,
                plane.blend,
                plane.opacity,
            );
        }
    }

    let Some(rt) = scene_rt else {
        state.active_post_stage_count = 0;
        return;
    };

    let post_planes: Vec<_> = if hide_for_mode7 {
        Vec::new()
    } else {
        ppu_state
            .overlay_planes
            .iter()
            .filter(|plane| plane.lane == OverlayPriorityLane::AboveObjAndHighBg)
            .take(MAX_POST_OVERLAY_STAGES)
            .collect()
    };

    while state.post_stages.len() < post_planes.len() {
        let Some(full_mesh) = state.fullscreen_quad_mesh.clone() else {
            break;
        };
        let Some(fallback_tex) = state.fallback_texture.clone() else {
            break;
        };
        let stage_idx = state.post_stages.len();
        let stage = spawn_post_stage(
            &mut commands,
            &mut images,
            &mut post_materials,
            full_mesh,
            rt.image.clone(),
            fallback_tex,
            lut_handle.clone(),
            rt.width,
            rt.height,
            stage_idx,
        );
        state.post_stages.push(stage);
    }

    let target_w = rt.width.max(1);
    let target_h = rt.height.max(1);
    let mut chain_input = rt.image.clone();
    let active_count = post_planes.len().min(state.post_stages.len());

    for (stage_idx, stage) in state.post_stages.iter_mut().enumerate() {
        if stage_idx < active_count {
            if (stage.width != target_w || stage.height != target_h)
                && let Some(mut img) = images.get_mut(&stage.target_image)
            {
                img.resize(Extent3d {
                    width: target_w,
                    height: target_h,
                    depth_or_array_layers: 1,
                });
                stage.width = target_w;
                stage.height = target_h;
            }
            if let Ok(mut cam) = post_cam_q.get_mut(stage.camera_entity) {
                cam.is_active = true;
            }
            let plane = post_planes[stage_idx];
            let scroll_px = eval_overlay_scroll_px(
                &plane.spec,
                map.tile_size,
                cam_tl,
                cam_delta,
                map_tick,
                sim_tick,
            );
            if let Some(mut mat) = post_materials.get_mut(&stage.material) {
                mat.scene_texture = chain_input.clone();
                mat.overlay_texture = plane.image.clone();
                mat.palette_lut = lut_handle.clone();
                mat.params = build_overlay_uniform(
                    (target_w as f32, target_h as f32),
                    (plane.width, plane.height),
                    scroll_px,
                    scanline_offset,
                    plane.spec.wrap,
                    plane.format,
                    plane.blend,
                    plane.opacity,
                );
            }
            chain_input = stage.target_image.clone();
        } else if let Ok(mut cam) = post_cam_q.get_mut(stage.camera_entity) {
            cam.is_active = false;
        }
    }

    state.active_post_stage_count = active_count;

    if let (Some(post), Some(crt_mats)) = (post_state, crt_materials.as_deref_mut())
        && let Some(mat_handle) = &post.material
        && let Some(current) = crt_mats.get(mat_handle)
        && current.scene_texture != chain_input
        && let Some(mut mat) = crt_mats.get_mut(mat_handle)
    {
        mat.scene_texture = chain_input;
    }
}

#[cfg(test)]
mod tests {
    use pendulum_core::blend_pixel;
    use pendulum_schema::Rgba8;

    use super::*;

    fn linear_channel_to_srgb(c: f32) -> f32 {
        let x = c.clamp(0.0, 1.0);
        if x <= 0.003_130_8 {
            x * 12.92
        } else {
            1.055 * x.powf(1.0 / 2.4) - 0.055
        }
    }

    fn srgb_channel_to_linear(c: f32) -> f32 {
        let x = c.clamp(0.0, 1.0);
        if x <= 0.040_45 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    }

    #[test]
    fn embedded_overlay_wgsl_shaders_define_expected_bindings_and_math() {
        let world_src = include_str!("ppu_overlay_world.wgsl");
        assert!(world_src.contains("struct PpuOverlayUniform"));
        assert!(world_src.contains("@group(2) @binding(0) var overlay_texture"));
        assert!(world_src.contains("@group(2) @binding(1) var palette_lut"));
        assert!(world_src.contains("@group(2) @binding(2) var<uniform> u"));
        assert!(world_src.contains("fn rem_euclid_i32("));
        assert!(world_src.contains("fn fragment("));

        let post_src = include_str!("ppu_overlay_post.wgsl");
        assert!(post_src.contains("struct PpuOverlayUniform"));
        assert!(post_src.contains("@group(2) @binding(0) var scene_texture"));
        assert!(post_src.contains("@group(2) @binding(1) var overlay_texture"));
        assert!(post_src.contains("@group(2) @binding(2) var palette_lut"));
        assert!(post_src.contains("@group(2) @binding(3) var<uniform> u"));
        assert!(post_src.contains("fn linear_channel_to_srgb("));
        assert!(post_src.contains("fn srgb_channel_to_linear("));
        assert!(post_src.contains("fn u8_to_rgb5("));
        assert!(post_src.contains("fn expand_rgb5_to_u8("));
        assert!(post_src.contains("fn fragment("));
    }

    #[test]
    fn shader_srgb_roundtrip_and_5bit_alpha_half_match_core_across_all_1024_pairs() {
        for v in 0u32..=255 {
            let lin = srgb_channel_to_linear(v as f32 / 255.0);
            let back = (linear_channel_to_srgb(lin) * 255.0)
                .round()
                .clamp(0.0, 255.0) as u32;
            assert_eq!(back, v, "sRGB roundtrip mismatch at {v}");
        }

        for d5 in 0u16..=31 {
            let d8 = Rgba8::expand_channel_5bit(d5);
            for s5 in 0u16..=31 {
                let s8 = Rgba8::expand_channel_5bit(s5);
                let dst_u8 = (linear_channel_to_srgb(srgb_channel_to_linear(f32::from(d8) / 255.0))
                    * 255.0)
                    .round() as u32;
                let src_u8 = (linear_channel_to_srgb(srgb_channel_to_linear(f32::from(s8) / 255.0))
                    * 255.0)
                    .round() as u32;
                let d5_gpu = (dst_u8 * 31 + 127) / 255;
                let s5_gpu = (src_u8 * 31 + 127) / 255;
                let out_u8 = (((d5_gpu + s5_gpu) >> 1) * 255 + 15) / 31;
                let gpu_final =
                    (linear_channel_to_srgb(srgb_channel_to_linear(out_u8 as f32 / 255.0)) * 255.0)
                        .round() as u8;

                let cpu = blend_pixel(
                    Rgba8 {
                        r: d8,
                        g: d8,
                        b: d8,
                        a: 255,
                    },
                    Rgba8 {
                        r: s8,
                        g: s8,
                        b: s8,
                        a: 255,
                    },
                    BlendMode::AlphaHalf,
                    1.0,
                );
                assert_eq!(gpu_final, cpu.r, "5-bit AlphaHalf mismatch at ({d5}, {s5})");
            }
        }
    }
}
