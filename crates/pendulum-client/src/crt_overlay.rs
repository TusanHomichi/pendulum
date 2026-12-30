use bevy::asset::uuid_handle;
use bevy::camera::visibility::RenderLayers;
use bevy::camera::{ClearColorConfig, ScalingMode, Viewport};
use bevy::image::ImageSampler;
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, Extent3d, ShaderType, TextureFormat};
use bevy::shader::{Shader, ShaderRef};
use bevy::sprite_render::{AlphaMode2d, Material2d, Material2dPlugin};
use kit_bevy_host::DisplayOutputTarget;
use kit_bevy_shell::presentation::ShaderOverrides;
use pendulum_core::{BUILTIN_BATTLE_EFFECT_WGSL, SHADER_SLOT_BATTLE_EFFECT, SHADER_SLOT_POST_CRT};

use crate::presentation::{
    BUILTIN_POST_CRT_WGSL, PresentationSyncSet, build_validated_pack_shader,
};
use pendulum_core::viewport::{
    SNES_LOGICAL_HEIGHT, SNES_LOGICAL_WIDTH, ViewportMetrics, ViewportRect,
    compute_local_bottom_blank_rows, resolve_bottom_blank_rows,
};
use pendulum_schema::{ScalingFilter, ShaderPreset};

use crate::ending_ui::EndingInputSet;
use crate::launcher::{LauncherInputSet, LauncherState};
use crate::menu_state::FieldMenuState;
use crate::menu_ui::MenuInputSet;
use crate::mod_manager::ModManagerState;
use crate::mod_manager_ui::ModManagerInputSet;
use crate::settings_store::SettingsState;
use crate::ui::SettingsInputSet;
use crate::world::{SimResource, WorldSyncSet};

/// Ordering set for post-process render target sizing and uniform updates.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct PostProcessSyncSet;

/// Render layer holding the offscreen SNES scene (world planes, sprites, battle, Mode 7, HDMA).
pub const WORLD_RENDER_LAYER: usize = 0;
const POST_PROCESS_LAYER: usize = 1;
const UI_ONLY_LAYER: usize = 2;
const DISPLAY_CAMERA_ORDER: isize = 10;
const UI_CAMERA_ORDER: isize = 11;

/// Offscreen texture receiving the logical world camera output before final upscaling & CRT pass.
#[derive(Resource, Clone)]
pub struct SceneRenderTarget {
    pub image: Handle<Image>,
    pub width: u32,
    pub height: u32,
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
pub(crate) struct CrtPostMaterial {
    #[texture(0)]
    #[sampler(1)]
    pub(crate) scene_texture: Handle<Image>,
    #[uniform(2)]
    params: CrtPostUniform,
}

/// Dedicated static shader handles populated synchronously in `Assets<Shader>`
/// (eliminating async `AssetServer` load races with mod overrides).
pub(crate) const CRT_POST_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("8c3f6a70-2e63-44a4-9f31-1b96d8351c01");
pub(crate) const BATTLE_EFFECT_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("8c3f6a70-2e63-44a4-9f31-1b96d8351c02");

impl Material2d for CrtPostMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(CRT_POST_SHADER_HANDLE)
    }

    fn alpha_mode(&self) -> AlphaMode2d {
        AlphaMode2d::Opaque
    }
}

/// Optional fullscreen battle-effect overlay material bound to the
/// `"battle.effect"` moddable shader slot. Hidden when built-in or outside
/// battle; visible with `ValidateShader::Enabled` when a pack supplies a
/// validated `shaders/battle.effect.wgsl` override.
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone, Default)]
pub(crate) struct BattleEffectMaterial {}

impl Material2d for BattleEffectMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Handle(BATTLE_EFFECT_SHADER_HANDLE)
    }

    fn alpha_mode(&self) -> AlphaMode2d {
        AlphaMode2d::Blend
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AppliedShaderKey {
    pub(crate) owner: Option<String>,
    pub(crate) used_fallback: bool,
    pub(crate) wgsl: String,
}

#[derive(Component)]
struct DisplayCamera;

#[derive(Component)]
struct PostProcessQuad;

#[derive(Component)]
struct BattleEffectQuad;

#[derive(Component)]
struct UiCamera;

#[derive(Resource, Default)]
pub(crate) struct PostProcessState {
    pub(crate) material: Option<Handle<CrtPostMaterial>>,
    pub(crate) crt_shader: Option<Handle<Shader>>,
    pub(crate) applied_crt: Option<AppliedShaderKey>,
    pub(crate) active_crt_override_owner: Option<String>,
    pub(crate) used_crt_fallback: bool,
    pub(crate) battle_effect_material: Option<Handle<BattleEffectMaterial>>,
    pub(crate) battle_effect_shader: Option<Handle<Shader>>,
    pub(crate) applied_battle_effect: Option<AppliedShaderKey>,
    pub(crate) active_battle_effect_owner: Option<String>,
}

type PostProcessInputs<'w> = (
    Res<'w, ActiveViewportMetrics>,
    Res<'w, SettingsState>,
    Option<Res<'w, SimResource>>,
    Option<Res<'w, FieldMenuState>>,
    Option<Res<'w, LauncherState>>,
    Option<Res<'w, ModManagerState>>,
);

/// Builds the shader uniform parameters for the current display preset, scaling filter, viewport,
/// and active bottom-blank row count.
pub fn build_crt_post_uniform(
    metrics: ViewportMetrics,
    scaling: ScalingFilter,
    shader: ShaderPreset,
    active_bottom_blank_rows: u8,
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
    let local_blank_rows =
        compute_local_bottom_blank_rows(metrics.logical_height, active_bottom_blank_rows);
    CrtPostUniform {
        dims: Vec4::new(
            metrics.logical_width.max(1.0),
            metrics.logical_height.max(1.0),
            metrics.output_rect.width.max(1) as f32,
            metrics.output_rect.height.max(1) as f32,
        ),
        params: Vec4::new(
            shader_mode,
            scaling_mode,
            metrics.pixel_aspect_x,
            local_blank_rows,
        ),
        crt_tuning,
    }
}

fn post_process_uniform_from_inputs(inputs: &PostProcessInputs<'_>) -> CrtPostUniform {
    let (viewport, settings, sim, menu, launcher, mod_manager) = inputs;
    // Field and on-map battle share the world's scanlines. The other
    // screens use the whole target, including the frame that opens them.
    let active_blank_rows = sim.as_ref().map_or(0, |world| {
        let sim = &world.sim;
        let full_screen = settings.menu_open
            || menu.as_ref().is_some_and(|menu| menu.open)
            || launcher.as_ref().is_some_and(|launcher| launcher.open)
            || mod_manager.as_ref().is_some_and(|manager| manager.open)
            || sim.is_mode7_active()
            || sim.active_shop().is_some()
            || sim.active_ending().is_some();
        resolve_bottom_blank_rows(sim.current_map().bottom_blank_rows, full_screen)
    });
    build_crt_post_uniform(
        viewport.metrics,
        settings.settings.graphics.scaling,
        settings.settings.graphics.shader,
        active_blank_rows,
    )
}

pub fn plugin(app: &mut App) {
    app.add_plugins((
        Material2dPlugin::<CrtPostMaterial>::default(),
        Material2dPlugin::<BattleEffectMaterial>::default(),
    ))
    .init_resource::<SceneRenderTarget>()
    .init_resource::<ActiveViewportMetrics>()
    .init_resource::<PostProcessState>()
    .add_systems(Startup, setup_post_process_stage)
    .add_systems(
        Update,
        sync_post_process_stage
            .in_set(PostProcessSyncSet)
            .after(WorldSyncSet)
            .after(ModManagerInputSet)
            .after(EndingInputSet)
            .after(MenuInputSet)
            .after(SettingsInputSet)
            .after(LauncherInputSet)
            .after(PresentationSyncSet),
    );
}

#[allow(clippy::too_many_arguments)]
fn setup_post_process_stage(
    mut commands: Commands,
    scene_rt: Res<SceneRenderTarget>,
    output_target: Option<Res<DisplayOutputTarget>>,
    inputs: PostProcessInputs,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<CrtPostMaterial>>,
    mut battle_materials: Option<ResMut<Assets<BattleEffectMaterial>>>,
    mut shader_assets: Option<ResMut<Assets<Shader>>>,
    mut state: ResMut<PostProcessState>,
) {
    if let Some(shaders) = shader_assets.as_deref_mut() {
        let _ = shaders.insert(
            &CRT_POST_SHADER_HANDLE,
            Shader::from_wgsl(BUILTIN_POST_CRT_WGSL.to_owned(), "crt_post.wgsl"),
        );
        state.crt_shader = Some(CRT_POST_SHADER_HANDLE);
        let _ = shaders.insert(
            &BATTLE_EFFECT_SHADER_HANDLE,
            Shader::from_wgsl(BUILTIN_BATTLE_EFFECT_WGSL.to_owned(), "battle_effect.wgsl"),
        );
        state.battle_effect_shader = Some(BATTLE_EFFECT_SHADER_HANDLE);
    }
    let mat_handle = materials.add(CrtPostMaterial {
        scene_texture: scene_rt.image.clone(),
        params: post_process_uniform_from_inputs(&inputs),
    });
    state.material = Some(mat_handle.clone());
    if let Some(battle_mats) = battle_materials.as_deref_mut() {
        let battle_mat = battle_mats.add(BattleEffectMaterial::default());
        state.battle_effect_material = Some(battle_mat.clone());
        commands.spawn((
            BattleEffectQuad,
            Mesh2d(meshes.add(Rectangle::new(2.0, 2.0))),
            MeshMaterial2d(battle_mat),
            Transform::from_xyz(0.0, 0.0, 0.5),
            Visibility::Hidden,
            RenderLayers::layer(POST_PROCESS_LAYER),
        ));
    }

    let mut display_cam = commands.spawn((
        DisplayCamera,
        Camera2d,
        Camera {
            order: DISPLAY_CAMERA_ORDER,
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
        display_cam.insert(target.render_target());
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
            order: UI_CAMERA_ORDER,
            clear_color: ClearColorConfig::None,
            ..default()
        },
        IsDefaultUiCamera,
        RenderLayers::layer(UI_ONLY_LAYER),
    ));
    if let Some(target) = output_target.as_deref() {
        ui_cam.insert(target.render_target());
    }
}

#[allow(clippy::too_many_arguments)]
fn sync_post_process_stage(
    mut scene_rt: ResMut<SceneRenderTarget>,
    inputs: PostProcessInputs,
    mut state: ResMut<PostProcessState>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<CrtPostMaterial>>,
    mut display_cam_q: Query<&mut Camera, With<DisplayCamera>>,
    mut battle_quad_q: Query<&mut Visibility, With<BattleEffectQuad>>,
    shader_overrides: Option<Res<ShaderOverrides>>,
    mut shader_assets: Option<ResMut<Assets<Shader>>>,
) {
    let viewport = &inputs.0;
    let target_w = viewport.metrics.logical_width.round().max(1.0) as u32;
    let target_h = viewport.metrics.logical_height.round().max(1.0) as u32;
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
        mat.params = post_process_uniform_from_inputs(&inputs);
    }

    if let Some(overrides) = shader_overrides {
        let state = &mut *state;
        sync_slot_shader_asset(
            overrides.as_ref(),
            SHADER_SLOT_POST_CRT,
            "crt_post.wgsl",
            CRT_POST_SHADER_HANDLE,
            &mut state.crt_shader,
            &mut state.applied_crt,
            &mut state.active_crt_override_owner,
            Some(&mut state.used_crt_fallback),
            shader_assets.as_deref_mut(),
        );
        sync_slot_shader_asset(
            overrides.as_ref(),
            SHADER_SLOT_BATTLE_EFFECT,
            "battle_effect.wgsl",
            BATTLE_EFFECT_SHADER_HANDLE,
            &mut state.battle_effect_shader,
            &mut state.applied_battle_effect,
            &mut state.active_battle_effect_owner,
            None,
            shader_assets.as_deref_mut(),
        );
    }

    let in_battle = inputs
        .2
        .as_ref()
        .is_some_and(|world| world.sim.active_battle().is_some());
    let show_battle_effect = in_battle && state.active_battle_effect_owner.is_some();
    for mut vis in &mut battle_quad_q {
        let target = if show_battle_effect {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
        if *vis != target {
            *vis = target;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn sync_slot_shader_asset(
    overrides: &ShaderOverrides,
    slot_id: &str,
    shader_file: &str,
    static_handle: Handle<Shader>,
    handle_slot: &mut Option<Handle<Shader>>,
    applied_key: &mut Option<AppliedShaderKey>,
    active_owner: &mut Option<String>,
    used_fallback_out: Option<&mut bool>,
    shader_assets: Option<&mut Assets<Shader>>,
) {
    let Some(resolved) = overrides.resolve(slot_id) else {
        return;
    };
    let next_key = AppliedShaderKey {
        owner: resolved.owner.map(|o| o.as_str().to_owned()),
        used_fallback: resolved.used_fallback,
        wgsl: resolved.wgsl.to_owned(),
    };
    if applied_key.as_ref() == Some(&next_key) {
        return;
    }
    let next_shader = if resolved.owner.is_some() {
        build_validated_pack_shader(resolved.wgsl, shader_file)
    } else {
        Shader::from_wgsl(resolved.wgsl.to_owned(), shader_file.to_owned())
    };
    if let Some(shaders) = shader_assets {
        if shaders.insert(&static_handle, next_shader).is_err() {
            return;
        }
        *handle_slot = Some(static_handle);
    }
    *active_owner = next_key.owner.clone();
    if let Some(flag) = used_fallback_out {
        *flag = next_key.used_fallback;
    }
    *applied_key = Some(next_key);
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use bevy::camera::RenderTarget;
    use bevy::render::render_resource::TextureUsages;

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
                DisplayOutputTarget::insert_into(
                    app.world_mut(),
                    NonZeroU32::new(SNES_LOGICAL_WIDTH).unwrap(),
                    NonZeroU32::new(SNES_LOGICAL_HEIGHT).unwrap(),
                )
                .unwrap();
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
                let output = world.resource::<DisplayOutputTarget>().image();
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

        let raw =
            build_crt_post_uniform(metrics, ScalingFilter::Integer, ShaderPreset::CrispRaw, 0);
        assert_eq!(raw.dims, Vec4::new(320.0, 224.0, 960.0, 672.0));
        assert_eq!(raw.params.x, 0.0);
        assert_eq!(raw.params.y, 0.0);
        assert_eq!(raw.params.w, 0.0);
        assert_eq!(raw.crt_tuning.x, 0.0);
        assert_eq!(raw.crt_tuning.w, 0.0);

        let blanked =
            build_crt_post_uniform(metrics, ScalingFilter::Integer, ShaderPreset::CrispRaw, 13);
        assert_eq!(blanked.params.w, 13.0);

        let room_208 = ViewportMetrics {
            logical_height: 208.0,
            ..metrics
        };
        assert_eq!(
            build_crt_post_uniform(room_208, ScalingFilter::Integer, ShaderPreset::CrispRaw, 13)
                .params
                .w,
            5.0
        );
        let room_192 = ViewportMetrics {
            logical_height: 192.0,
            ..metrics
        };
        assert_eq!(
            build_crt_post_uniform(room_192, ScalingFilter::Integer, ShaderPreset::CrispRaw, 13)
                .params
                .w,
            0.0
        );

        let subtle = build_crt_post_uniform(
            metrics,
            ScalingFilter::SharpBilinear,
            ShaderPreset::CrtSubtle,
            13,
        );
        assert_eq!(subtle.params.x, 1.0);
        assert_eq!(subtle.params.y, 1.0);
        assert_eq!(subtle.params.w, 13.0);
        assert!(subtle.crt_tuning.x > 0.0);
        assert!(subtle.crt_tuning.w > 0.0);

        let classic = build_crt_post_uniform(
            metrics,
            ScalingFilter::SharpBilinear,
            ShaderPreset::CrtClassic,
            0,
        );
        assert_eq!(classic.params.x, 2.0);
        assert_eq!(classic.params.w, 0.0);
        assert!(classic.crt_tuning.x > subtle.crt_tuning.x);
        assert!(classic.crt_tuning.w > subtle.crt_tuning.w);
    }

    #[test]
    fn sync_post_process_stage_tracks_blanking_across_field_battle_overlays_mode7_and_maps() {
        use std::fs;
        use std::path::Path;

        use kit_pack::PackKind;
        use kit_pack::manifest::PackId;
        use pendulum_core::{FLIGHT_TRANSITION_TICKS, InputFrame};
        use pendulum_schema::PackManifest;

        use crate::mod_manager::PackDirs;
        use crate::world::mount_sim;

        let temp_dir = std::env::temp_dir().join(format!(
            "pendulum-crt-blank-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let overlay = temp_dir.join("overlay");
        fs::create_dir_all(overlay.join("patches/maps")).expect("create patches dir");
        fs::create_dir_all(overlay.join("assets/scripts")).expect("create scripts dir");

        let manifest = PackManifest::try_new(
            "crt_blank_overlay",
            "CRT Blank Overlay",
            "0.1.0",
            PackKind::Overlay,
        )
        .expect("overlay manifest")
        .with_requires(PackId::new("sandbox").unwrap(), Default::default());
        fs::write(
            overlay.join("mod.json"),
            manifest
                .to_json_pretty_compact_game()
                .expect("serialize overlay manifest"),
        )
        .expect("write overlay manifest");
        fs::write(
            overlay.join("patches/maps/clockwork_square.json"),
            r#"{ "bottom_blank_rows": 13 }"#,
        )
        .expect("write square patch");
        fs::write(
            overlay.join("patches/maps/fairground_plaza.json"),
            r#"{ "bottom_blank_rows": 13 }"#,
        )
        .expect("write plaza patch");
        fs::write(
            overlay.join("patches/maps/clockwork_overworld.json"),
            r#"{ "bottom_blank_rows": 13 }"#,
        )
        .expect("write overworld mode7 suppression patch");
        fs::write(
            overlay.join("assets/scripts/fairground_plaza.script"),
            "handler init(\"fairground_plaza\") {\n  start_battle(\"probe_fight\", \"enemy.clockwork_beetle\")\n}\n",
        )
        .expect("write plaza battle script");

        let sandbox = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        let (stack, sim) = mount_sim(&[sandbox.clone(), overlay]).expect("mount sandbox + overlay");
        let settings = SettingsState::in_memory(default(), temp_dir.join("settings.json"));
        let dirs = PackDirs {
            packs_dir: temp_dir.join("packs"),
            base_dir: temp_dir.join("base"),
            sandbox_dir: sandbox,
            extra: Vec::new(),
        };
        let launcher = LauncherState::unscanned(
            dirs.base_dir.clone(),
            dirs.sandbox_dir.clone(),
            temp_dir.join("roms"),
        );
        let mod_manager = ModManagerState::new(dirs, &settings.mods);
        let field_menu = FieldMenuState::new(temp_dir.join("saves"));

        let mut app = App::new();
        app.init_resource::<Assets<Image>>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<CrtPostMaterial>>()
            .init_resource::<SceneRenderTarget>()
            .init_resource::<ActiveViewportMetrics>()
            .init_resource::<PostProcessState>()
            .insert_resource(settings)
            .insert_resource(launcher)
            .insert_resource(mod_manager)
            .insert_resource(field_menu)
            .insert_resource(SimResource {
                sim,
                stack,
                pack_generation: 0,
                rendered_map_id: String::new(),
                queued_confirm: false,
                queued_cancel: false,
            })
            .add_systems(Startup, setup_post_process_stage)
            .add_systems(Update, sync_post_process_stage);

        let read_blank_rows = |app: &App| -> f32 {
            let handle = app
                .world()
                .resource::<PostProcessState>()
                .material
                .as_ref()
                .expect("post process material");
            app.world()
                .resource::<Assets<CrtPostMaterial>>()
                .get(handle)
                .expect("material asset")
                .params
                .params
                .w
        };

        // 1. Indoor field map (`clockwork_square`, patched bottom_blank_rows = 13): blanking active.
        app.update();
        assert_eq!(read_blank_rows(&app), 13.0);

        // 2. Full-screen overlays suppress blanking on the exact same update frame and restore on close.
        app.world_mut().resource_mut::<FieldMenuState>().open = true;
        app.update();
        assert_eq!(read_blank_rows(&app), 0.0);
        app.world_mut().resource_mut::<FieldMenuState>().open = false;
        app.update();
        assert_eq!(read_blank_rows(&app), 13.0);

        app.world_mut().resource_mut::<SettingsState>().menu_open = true;
        app.update();
        assert_eq!(read_blank_rows(&app), 0.0);
        app.world_mut().resource_mut::<SettingsState>().menu_open = false;
        app.update();
        assert_eq!(read_blank_rows(&app), 13.0);

        app.world_mut().resource_mut::<LauncherState>().open = true;
        app.update();
        assert_eq!(read_blank_rows(&app), 0.0);
        app.world_mut().resource_mut::<LauncherState>().open = false;
        app.update();
        assert_eq!(read_blank_rows(&app), 13.0);

        app.world_mut().resource_mut::<ModManagerState>().open = true;
        app.update();
        assert_eq!(read_blank_rows(&app), 0.0);
        app.world_mut().resource_mut::<ModManagerState>().open = false;
        app.update();
        assert_eq!(read_blank_rows(&app), 13.0);

        app.world_mut()
            .resource_mut::<SimResource>()
            .sim
            .open_shop("shop.clockwork_armory")
            .expect("open shop");
        app.update();
        assert_eq!(read_blank_rows(&app), 0.0);
        app.world_mut()
            .resource_mut::<SimResource>()
            .sim
            .close_shop();
        app.update();
        assert_eq!(read_blank_rows(&app), 13.0);

        assert!(
            app.world_mut()
                .resource_mut::<SimResource>()
                .sim
                .start_ending(Some("ending.quiet_clockwork"))
        );
        app.update();
        assert_eq!(read_blank_rows(&app), 0.0);
        app.world_mut()
            .resource_mut::<SimResource>()
            .sim
            .dismiss_ending();
        app.update();
        assert_eq!(read_blank_rows(&app), 13.0);

        // 3. Seamless on-map battle on blanked indoor map preserves bottom 13 blank rows.
        {
            let mut sim_res = app.world_mut().resource_mut::<SimResource>();
            sim_res
                .sim
                .enter_map("fairground_plaza", Some("default"))
                .expect("enter plaza");
            sim_res.sim.tick(InputFrame::default());
            assert!(
                sim_res.sim.active_battle().is_some(),
                "expected active on-map battle on fairground_plaza"
            );
        }
        app.update();
        assert_eq!(read_blank_rows(&app), 13.0);

        // 4. Switching to an unpatched map (`gale_ridge`, bottom_blank_rows = 0) clears blanking.
        {
            let mut sim_res = app.world_mut().resource_mut::<SimResource>();
            sim_res
                .sim
                .enter_map("gale_ridge", Some("from_fairground"))
                .expect("enter unblanked map");
            assert_eq!(sim_res.sim.current_map().bottom_blank_rows, 0);
        }
        app.update();
        assert_eq!(read_blank_rows(&app), 0.0);

        // 5. Mode 7 suppresses blanking even on a map declaring bottom_blank_rows = 13.
        {
            let mut sim_res = app.world_mut().resource_mut::<SimResource>();
            sim_res
                .sim
                .enter_map("clockwork_overworld", Some("from_square"))
                .expect("enter overworld");
            assert_eq!(sim_res.sim.current_map().bottom_blank_rows, 13);
            assert!(!sim_res.sim.is_mode7_active());
        }
        app.update();
        assert_eq!(read_blank_rows(&app), 13.0);

        {
            let mut sim_res = app.world_mut().resource_mut::<SimResource>();
            for _ in 0..22 {
                sim_res.sim.tick(InputFrame {
                    move_x: 1,
                    ..InputFrame::default()
                });
            }
            sim_res.sim.tick(InputFrame {
                confirm_pressed: true,
                ..InputFrame::default()
            });
            for _ in 0..usize::from(FLIGHT_TRANSITION_TICKS) {
                sim_res.sim.tick(InputFrame::default());
            }
            assert!(sim_res.sim.is_mode7_active());
        }
        app.update();
        assert_eq!(read_blank_rows(&app), 0.0);

        let _ = fs::remove_dir_all(&temp_dir);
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

    #[test]
    fn battle_effect_override_wires_validated_shader_and_toggles_visibility() {
        use bevy::shader::ValidateShader;
        use kit_pack::manifest::PackId;
        use kit_ui::ShaderLimits;
        use pendulum_core::{SHADER_SLOT_BATTLE_EFFECT, pendulum_shader_slots};

        let mut app = App::new();
        app.init_resource::<Assets<Image>>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<Shader>>()
            .init_resource::<Assets<CrtPostMaterial>>()
            .init_resource::<Assets<BattleEffectMaterial>>()
            .init_resource::<SceneRenderTarget>()
            .init_resource::<ActiveViewportMetrics>()
            .init_resource::<PostProcessState>()
            .insert_resource(SettingsState::in_memory(default(), "unused.json"));

        let mut overrides = ShaderOverrides::new();
        for spec in pendulum_shader_slots(crate::presentation::BUILTIN_POST_CRT_WGSL) {
            overrides.register_slot(spec);
        }
        let custom_battle_wgsl = "@fragment fn fs_main(@location(0) color: vec4<f32>) -> @location(0) vec4<f32> { return color * 0.75; }";
        overrides
            .apply_override(
                SHADER_SLOT_BATTLE_EFFECT,
                PackId::new("fx_mod").unwrap(),
                custom_battle_wgsl.to_owned(),
                &ShaderLimits::default(),
            )
            .expect("apply battle.effect override");
        app.insert_resource(overrides);
        app.add_systems(Startup, setup_post_process_stage)
            .add_systems(Update, sync_post_process_stage);
        app.update();

        let state = app.world().resource::<PostProcessState>();
        assert_eq!(state.active_battle_effect_owner.as_deref(), Some("fx_mod"));
        let shader_handle = state
            .battle_effect_shader
            .clone()
            .expect("battle_effect_shader handle inserted");
        let shader = app
            .world()
            .resource::<Assets<Shader>>()
            .get(&shader_handle)
            .expect("shader asset present");
        assert!(
            matches!(shader.validate_shader, ValidateShader::Enabled),
            "pack-supplied battle.effect shader MUST enable ValidateShader::Enabled"
        );
        // Outside battle, BattleEffectQuad stays hidden.
        let world = app.world_mut();
        let mut q = world.query_filtered::<&Visibility, With<BattleEffectQuad>>();
        assert_eq!(*q.single(world).expect("battle quad"), Visibility::Hidden);
    }
}
