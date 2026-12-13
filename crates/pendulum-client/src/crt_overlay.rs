use bevy::asset::{AssetPath, embedded_asset, embedded_path};
use bevy::camera::visibility::RenderLayers;
use bevy::camera::{ClearColorConfig, RenderTarget, ScalingMode, Viewport};
use bevy::image::ImageSampler;
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, Extent3d, ShaderType, TextureFormat, TextureUsages,
};
use bevy::shader::ShaderRef;
use bevy::sprite_render::{AlphaMode2d, Material2d, Material2dPlugin};
use pendulum_core::viewport::{
    SNES_LOGICAL_HEIGHT, SNES_LOGICAL_WIDTH, ViewportMetrics, ViewportRect,
};
use pendulum_schema::{ScalingFilter, ShaderPreset};

use crate::settings_store::SettingsState;
use crate::world::WorldSyncSet;

/// Render layer holding the offscreen SNES scene (world planes, sprites, battle, Mode 7, HDMA).
pub const WORLD_RENDER_LAYER: usize = 0;
const POST_PROCESS_LAYER: usize = 1;
const UI_ONLY_LAYER: usize = 2;

/// Offscreen texture receiving the logical world camera output before final upscaling & CRT pass.
#[derive(Resource, Clone)]
pub struct SceneRenderTarget {
    pub image: Handle<Image>,
    pub width: u32,
    pub height: u32,
}

/// When present, both the display pass and the UI draw onto this image.
#[derive(Resource, Clone)]
pub(crate) struct DisplayOutputTarget(pub Handle<Image>);

impl FromWorld for DisplayOutputTarget {
    fn from_world(world: &mut World) -> Self {
        let mut image = Image::new_target_texture(
            SNES_LOGICAL_WIDTH,
            SNES_LOGICAL_HEIGHT,
            TextureFormat::Rgba8UnormSrgb,
            None,
        );
        image.texture_descriptor.usage |= TextureUsages::COPY_SRC;
        image.sampler = ImageSampler::nearest();
        Self(world.resource_mut::<Assets<Image>>().add(image))
    }
}

impl FromWorld for SceneRenderTarget {
    fn from_world(world: &mut World) -> Self {
        let mut images = world.resource_mut::<Assets<Image>>();
        let mut rt_image = Image::new_target_texture(
            SNES_LOGICAL_WIDTH,
            SNES_LOGICAL_HEIGHT,
            TextureFormat::Rgba8UnormSrgb,
            None,
        );
        rt_image.sampler = ImageSampler::linear();
        let image = images.add(rt_image);
        Self {
            image,
            width: SNES_LOGICAL_WIDTH,
            height: SNES_LOGICAL_HEIGHT,
        }
    }
}

/// Latest resolved logical & window viewport geometry computed by `world::sync_entities_and_camera`.
#[derive(Resource, Debug, Clone, Copy)]
pub struct ActiveViewportMetrics {
    pub metrics: ViewportMetrics,
}

impl Default for ActiveViewportMetrics {
    fn default() -> Self {
        Self {
            metrics: ViewportMetrics {
                logical_width: SNES_LOGICAL_WIDTH as f32,
                logical_height: SNES_LOGICAL_HEIGHT as f32,
                pixel_aspect_x: 1.0,
                scale_factor: 1.0,
                output_rect: ViewportRect {
                    x: 0,
                    y: 0,
                    width: SNES_LOGICAL_WIDTH,
                    height: SNES_LOGICAL_HEIGHT,
                },
                pillarboxed_room: false,
            },
        }
    }
}

/// Packed GPU uniforms driving `crt_post.wgsl`.
#[derive(ShaderType, Clone, Copy, Debug, PartialEq)]
pub struct CrtPostUniform {
    pub dims: Vec4,
    pub params: Vec4,
    pub crt_tuning: Vec4,
}

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
struct CrtPostMaterial {
    #[texture(0)]
    #[sampler(1)]
    scene_texture: Handle<Image>,
    #[uniform(2)]
    params: CrtPostUniform,
}

impl Material2d for CrtPostMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Path(
            AssetPath::from_path_buf(embedded_path!("crt_post.wgsl")).with_source("embedded"),
        )
    }

    fn alpha_mode(&self) -> AlphaMode2d {
        AlphaMode2d::Opaque
    }
}

#[derive(Component)]
struct DisplayCamera;

#[derive(Component)]
struct PostProcessQuad;

#[derive(Component)]
struct UiCamera;

#[derive(Resource, Default)]
struct PostProcessState {
    material: Option<Handle<CrtPostMaterial>>,
}

/// Builds the shader uniform parameters for the current display preset, scaling filter, and viewport.
pub fn build_crt_post_uniform(
    metrics: ViewportMetrics,
    scaling: ScalingFilter,
    shader: ShaderPreset,
) -> CrtPostUniform {
    let shader_mode = match shader {
        ShaderPreset::CrispRaw => 0.0,
        ShaderPreset::CrtSubtle => 1.0,
        ShaderPreset::CrtClassic => 2.0,
    };
    let scaling_mode = match scaling {
        ScalingFilter::Integer => 0.0,
        ScalingFilter::SharpBilinear => 1.0,
    };
    let crt_tuning = match shader {
        ShaderPreset::CrispRaw => Vec4::new(0.0, 0.0, 1.0, 0.0),
        ShaderPreset::CrtSubtle => Vec4::new(0.06, 0.14, 1.04, 0.24),
        ShaderPreset::CrtClassic => Vec4::new(0.11, 0.28, 1.10, 0.48),
    };
    CrtPostUniform {
        dims: Vec4::new(
            metrics.logical_width.max(1.0),
            metrics.logical_height.max(1.0),
            metrics.output_rect.width.max(1) as f32,
            metrics.output_rect.height.max(1) as f32,
        ),
        params: Vec4::new(shader_mode, scaling_mode, metrics.pixel_aspect_x, 0.0),
        crt_tuning,
    }
}

pub fn plugin(app: &mut App) {
    embedded_asset!(app, "crt_post.wgsl");

    app.add_plugins(Material2dPlugin::<CrtPostMaterial>::default())
        .init_resource::<SceneRenderTarget>()
        .init_resource::<ActiveViewportMetrics>()
        .init_resource::<PostProcessState>()
        .add_systems(Startup, setup_post_process_stage)
        .add_systems(Update, sync_post_process_stage.after(WorldSyncSet));
}

#[allow(clippy::too_many_arguments)]
fn setup_post_process_stage(
    mut commands: Commands,
    scene_rt: Res<SceneRenderTarget>,
    output_target: Option<Res<DisplayOutputTarget>>,
    viewport: Res<ActiveViewportMetrics>,
    settings: Res<SettingsState>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<CrtPostMaterial>>,
    mut state: ResMut<PostProcessState>,
) {
    let mat_handle = materials.add(CrtPostMaterial {
        scene_texture: scene_rt.image.clone(),
        params: build_crt_post_uniform(
            viewport.metrics,
            settings.settings.graphics.scaling,
            settings.settings.graphics.shader,
        ),
    });
    state.material = Some(mat_handle.clone());

    let mut display_cam = commands.spawn((
        DisplayCamera,
        Camera2d,
        Camera {
            order: 1,
            ..default()
        },
        RenderLayers::layer(POST_PROCESS_LAYER),
        Projection::Orthographic(OrthographicProjection {
            scaling_mode: ScalingMode::Fixed {
                width: 2.0,
                height: 2.0,
            },
            ..OrthographicProjection::default_2d()
        }),
    ));
    if let Some(target) = output_target.as_deref() {
        display_cam.insert(RenderTarget::Image(target.0.clone().into()));
    }

    commands.spawn((
        PostProcessQuad,
        Mesh2d(meshes.add(Rectangle::new(2.0, 2.0))),
        MeshMaterial2d(mat_handle),
        Transform::from_xyz(0.0, 0.0, 0.0),
        RenderLayers::layer(POST_PROCESS_LAYER),
    ));

    let mut ui_cam = commands.spawn((
        UiCamera,
        Camera2d,
        Camera {
            order: 2,
            clear_color: ClearColorConfig::None,
            ..default()
        },
        IsDefaultUiCamera,
        RenderLayers::layer(UI_ONLY_LAYER),
    ));
    if let Some(target) = output_target.as_deref() {
        ui_cam.insert(RenderTarget::Image(target.0.clone().into()));
    }
}

fn sync_post_process_stage(
    mut scene_rt: ResMut<SceneRenderTarget>,
    viewport: Res<ActiveViewportMetrics>,
    settings: Res<SettingsState>,
    state: Res<PostProcessState>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<CrtPostMaterial>>,
    mut display_cam_q: Query<&mut Camera, With<DisplayCamera>>,
) {
    let target_w = (viewport.metrics.logical_width.round().max(1.0)) as u32;
    let target_h = (viewport.metrics.logical_height.round().max(1.0)) as u32;
    if (scene_rt.width != target_w || scene_rt.height != target_h)
        && let Some(mut image) = images.get_mut(&scene_rt.image)
    {
        image.resize(Extent3d {
            width: target_w,
            height: target_h,
            depth_or_array_layers: 1,
        });
        scene_rt.width = target_w;
        scene_rt.height = target_h;
    }

    if let Ok(mut cam) = display_cam_q.single_mut() {
        let r = viewport.metrics.output_rect;
        cam.viewport = Some(Viewport {
            physical_position: UVec2::new(r.x, r.y),
            physical_size: UVec2::new(r.width.max(1), r.height.max(1)),
            ..default()
        });
    }

    if let Some(handle) = &state.material
        && let Some(mut mat) = materials.get_mut(handle)
    {
        mat.params = build_crt_post_uniform(
            viewport.metrics,
            settings.settings.graphics.scaling,
            settings.settings.graphics.shader,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_cameras_share_the_output_and_the_ui_preserves_the_display() {
        for offscreen in [false, true] {
            let mut app = App::new();
            app.init_resource::<Assets<Image>>()
                .init_resource::<Assets<Mesh>>()
                .init_resource::<Assets<CrtPostMaterial>>()
                .init_resource::<SceneRenderTarget>()
                .init_resource::<ActiveViewportMetrics>()
                .init_resource::<PostProcessState>()
                .insert_resource(SettingsState::in_memory(default(), "unused.json"))
                .add_systems(Startup, setup_post_process_stage);
            if offscreen {
                app.init_resource::<DisplayOutputTarget>();
            }
            app.update();
            let world = app.world_mut();
            let mut display =
                world.query_filtered::<(&Camera, &RenderTarget), With<DisplayCamera>>();
            let mut ui = world.query_filtered::<(&Camera, &RenderTarget), (With<UiCamera>, With<IsDefaultUiCamera>)>();
            let (display, canvas) = display.single(world).unwrap();
            let (ui, overlay) = ui.single(world).unwrap();
            assert!(display.order < ui.order);
            assert!(matches!(ui.clear_color, ClearColorConfig::None));
            if offscreen {
                let output = &world.resource::<DisplayOutputTarget>().0;
                assert_ne!(output, &world.resource::<SceneRenderTarget>().image);
                assert_eq!(canvas.as_image(), Some(output));
                assert_eq!(overlay.as_image(), Some(output));
                let images = world.resource::<Assets<Image>>();
                let descriptor = &images.get(output).unwrap().texture_descriptor;
                assert_eq!((descriptor.size.width, descriptor.size.height), (256, 224));
                assert_eq!(descriptor.format, TextureFormat::Rgba8UnormSrgb);
                assert!(
                    descriptor
                        .usage
                        .contains(TextureUsages::COPY_SRC | TextureUsages::RENDER_ATTACHMENT)
                );
            } else {
                for target in [canvas, overlay] {
                    assert!(matches!(
                        target,
                        RenderTarget::Window(bevy::window::WindowRef::Primary)
                    ));
                }
            }
        }
    }

    #[test]
    fn builds_uniforms_across_all_shader_and_scaling_presets() {
        let metrics = ViewportMetrics {
            logical_width: 320.0,
            logical_height: 224.0,
            pixel_aspect_x: 8.0 / 7.0,
            scale_factor: 3.0,
            output_rect: ViewportRect {
                x: 64,
                y: 24,
                width: 960,
                height: 672,
            },
            pillarboxed_room: false,
        };

        let raw = build_crt_post_uniform(metrics, ScalingFilter::Integer, ShaderPreset::CrispRaw);
        assert_eq!(raw.dims, Vec4::new(320.0, 224.0, 960.0, 672.0));
        assert_eq!(raw.params.x, 0.0);
        assert_eq!(raw.params.y, 0.0);
        assert_eq!(raw.crt_tuning.x, 0.0);
        assert_eq!(raw.crt_tuning.w, 0.0);

        let subtle = build_crt_post_uniform(
            metrics,
            ScalingFilter::SharpBilinear,
            ShaderPreset::CrtSubtle,
        );
        assert_eq!(subtle.params.x, 1.0);
        assert_eq!(subtle.params.y, 1.0);
        assert!(subtle.crt_tuning.x > 0.0);
        assert!(subtle.crt_tuning.w > 0.0);

        let classic = build_crt_post_uniform(
            metrics,
            ScalingFilter::SharpBilinear,
            ShaderPreset::CrtClassic,
        );
        assert_eq!(classic.params.x, 2.0);
        assert!(classic.crt_tuning.x > subtle.crt_tuning.x);
        assert!(classic.crt_tuning.w > subtle.crt_tuning.w);
    }

    #[test]
    fn embedded_wgsl_shader_defines_expected_bindings_and_entry() {
        let src = include_str!("crt_post.wgsl");
        assert!(src.contains("struct CrtPostUniform"));
        assert!(src.contains("@group(2) @binding(0) var scene_texture"));
        assert!(src.contains("@group(2) @binding(1) var scene_sampler"));
        assert!(src.contains("@group(2) @binding(2) var<uniform> params"));
        assert!(src.contains("fn fragment("));
    }
}
