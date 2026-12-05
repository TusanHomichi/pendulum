use bevy::asset::{AssetPath, RenderAssetUsages, embedded_asset, embedded_path};
use bevy::camera::ScalingMode;
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, ShaderType};
use bevy::shader::ShaderRef;
use bevy::sprite_render::{AlphaMode2d, Material2d, Material2dPlugin};
use pendulum_core::{
    MODE7_CRAFT_SCREEN_V, Mode7Camera, WorldSim, composite_mode7_ground_rgba,
    palette_cycle_signature,
};
use pendulum_schema::{FontStyle, FramePacing, Mode7Config};

use crate::ppu_render::{PpuRenderState, PpuSyncSet, rgba_to_bevy_image};
use crate::settings_store::SettingsState;
use crate::world::{MainCamera, SimResource, WorldSyncSet};

const MODE7_PLANE_Z: f32 = 5.0;
const FLIGHT_SHADOW_Z: f32 = 14.0;
const FLIGHT_CRAFT_Z: f32 = 14.5;
const PARKED_CRAFT_Z: f32 = 12.2;

#[derive(ShaderType, Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Mode7Uniform {
    pub(crate) cam_pos_yaw_alt: Vec4,
    pub(crate) horizon_focal_aspect_fog: Vec4,
    pub(crate) map_size_wrap: Vec4,
    pub(crate) sky_top: Vec4,
    pub(crate) sky_horizon: Vec4,
}

#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
struct Mode7Material {
    #[texture(0)]
    #[sampler(1)]
    ground_texture: Handle<Image>,
    #[uniform(2)]
    params: Mode7Uniform,
}

impl Material2d for Mode7Material {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Path(
            AssetPath::from_path_buf(embedded_path!("mode7_plane.wgsl")).with_source("embedded"),
        )
    }

    fn alpha_mode(&self) -> AlphaMode2d {
        AlphaMode2d::Opaque
    }
}

#[derive(Component)]
struct Mode7PlaneEntity;

#[derive(Component)]
struct FlightCraftSprite;

#[derive(Component)]
struct FlightShadowSprite;

#[derive(Component)]
struct ParkedVehicleSprite;

#[derive(Component)]
struct Mode7FlightHudPanel;

#[derive(Component)]
struct Mode7FlightHudText;

#[derive(Resource, Default)]
struct Mode7RenderState {
    rendered_pack_generation: u64,
    rendered_map_id: String,
    last_palette_sig: u64,
    ground_image: Option<Handle<Image>>,
    material: Option<Handle<Mode7Material>>,
}

pub fn plugin(app: &mut App) {
    embedded_asset!(app, "mode7_plane.wgsl");

    app.add_plugins(Material2dPlugin::<Mode7Material>::default())
        .init_resource::<Mode7RenderState>()
        .add_systems(Startup, setup_mode7_visuals)
        .add_systems(
            Update,
            (
                sync_mode7_ground_texture
                    .after(PpuSyncSet)
                    .after(WorldSyncSet),
                sync_mode7_flight_scene.after(sync_mode7_ground_texture),
                sync_mode7_flight_hud,
            ),
        );
}

pub(crate) fn build_mode7_uniform(
    cam: &Mode7Camera,
    cfg: &Mode7Config,
    aspect: f32,
    map_w_px: f32,
    map_h_px: f32,
) -> Mode7Uniform {
    let to_linear_vec4 = |[r, g, b, a]: [u8; 4]| Color::srgba_u8(r, g, b, a).to_linear().to_vec4();
    Mode7Uniform {
        cam_pos_yaw_alt: Vec4::new(cam.x_px, cam.y_px, cam.yaw_rad, cam.altitude_px),
        horizon_focal_aspect_fog: Vec4::new(
            cfg.horizon_fraction,
            cfg.focal_length,
            aspect.max(1e-4),
            cfg.fog_strength,
        ),
        map_size_wrap: Vec4::new(
            map_w_px.max(1.0),
            map_h_px.max(1.0),
            if cfg.wrap_edges { 1.0 } else { 0.0 },
            0.0,
        ),
        sky_top: to_linear_vec4(cfg.sky_top),
        sky_horizon: to_linear_vec4(cfg.sky_horizon),
    }
}

pub(crate) fn format_flight_hud(sim: &WorldSim) -> Option<String> {
    let flight = sim.overworld_flight().filter(|f| f.is_airborne())?;
    let map = sim.current_map();
    let cfg = map.mode7.as_ref()?;
    let craft_name = cfg.vehicle_name.as_deref().unwrap_or("Overworld Craft");
    let tile_px = f32::from(map.tile_size.max(1));
    let (cx, cy) = flight.craft_pos_px();
    let tx = (cx / tile_px).floor() as i32;
    let ty = (cy / tile_px).floor() as i32;
    let alt = flight.altitude_px().round() as i32;
    let compass = flight.compass_label();
    let landing_status = if sim.can_land_overworld_vehicle() {
        "Clear"
    } else {
        "Blocked"
    };
    Some(format!(
        "FLIGHT [Mode 7] | {craft_name} | Heading: {compass} | Alt: {alt}px | Pos: ({tx}, {ty}) | [Up/Down] Fly  [Left/Right] Steer  [Z/X] Land ({landing_status})"
    ))
}

fn setup_mode7_visuals(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<Mode7Material>>,
    mut state: ResMut<Mode7RenderState>,
) {
    let blank = vec![0u8; 4];
    let ground_handle = images.add(Image::new(
        bevy::render::render_resource::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        bevy::render::render_resource::TextureDimension::D2,
        blank,
        bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    ));
    let mat_handle = materials.add(Mode7Material {
        ground_texture: ground_handle.clone(),
        params: Mode7Uniform::default(),
    });
    state.ground_image = Some(ground_handle);
    state.material = Some(mat_handle.clone());

    commands.spawn((
        Mode7PlaneEntity,
        Mesh2d(meshes.add(Rectangle::new(1.0, 1.0))),
        MeshMaterial2d(mat_handle),
        Transform::from_xyz(0.0, 0.0, MODE7_PLANE_Z),
        Visibility::Hidden,
    ));

    commands.spawn((
        FlightShadowSprite,
        Sprite::from_color(Color::srgba(0.04, 0.06, 0.12, 0.55), Vec2::new(16.0, 6.0)),
        Transform::from_xyz(0.0, 0.0, FLIGHT_SHADOW_Z),
        Visibility::Hidden,
    ));

    commands.spawn((
        FlightCraftSprite,
        Sprite::from_color(Color::srgb(0.92, 0.78, 0.34), Vec2::new(18.0, 14.0)),
        Transform::from_xyz(0.0, 0.0, FLIGHT_CRAFT_Z),
        Visibility::Hidden,
    ));

    commands.spawn((
        ParkedVehicleSprite,
        Sprite::from_color(Color::srgb(0.92, 0.78, 0.34), Vec2::new(16.0, 12.0)),
        Transform::from_xyz(0.0, 0.0, PARKED_CRAFT_Z),
        Visibility::Hidden,
    ));

    commands
        .spawn((
            Mode7FlightHudPanel,
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(12.0),
                bottom: Val::Px(16.0),
                padding: UiRect::axes(Val::Px(12.0), Val::Px(8.0)),
                border: UiRect::all(Val::Px(2.0)),
                ..default()
            },
            BackgroundColor(Color::srgba(0.06, 0.10, 0.22, 0.90)),
            BorderColor::all(Color::srgb(0.84, 0.80, 0.62)),
            Visibility::Hidden,
            GlobalZIndex(12),
        ))
        .with_child((
            Mode7FlightHudText,
            Text::new(""),
            TextFont::from_font_size(14.0),
            TextColor(Color::srgb(0.95, 0.96, 0.99)),
        ));
}

fn sync_mode7_ground_texture(
    sim_res: Res<SimResource>,
    ppu_state: Res<PpuRenderState>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<Mode7Material>>,
    mut state: ResMut<Mode7RenderState>,
) {
    let map = sim_res.sim.current_map();
    if map.mode7.is_none() {
        return;
    }

    let palette = map
        .palette
        .as_deref()
        .and_then(|id| sim_res.sim.db().palettes.get(id));
    let tick = sim_res.sim.tick_count();
    let pal_sig = palette_cycle_signature(palette, tick);

    let needs_refresh = state.rendered_pack_generation != sim_res.pack_generation
        || state.rendered_map_id != map.id
        || state.last_palette_sig != pal_sig;
    if !needs_refresh {
        return;
    }

    let (width, height, rgba) =
        composite_mode7_ground_rgba(map, palette, tick, &ppu_state.tilesets);
    let updated_in_place = state
        .ground_image
        .as_ref()
        .and_then(|handle| images.get_mut(handle))
        .is_some_and(|mut img| {
            if img.width() == width && img.height() == height {
                img.data = Some(rgba.clone());
                true
            } else {
                false
            }
        });
    if !updated_in_place {
        let new_handle = images.add(rgba_to_bevy_image(width, height, rgba));
        if let Some(mat_handle) = &state.material
            && let Some(mut mat) = materials.get_mut(mat_handle)
        {
            mat.ground_texture = new_handle.clone();
        }
        state.ground_image = Some(new_handle);
    }
    state.rendered_pack_generation = sim_res.pack_generation;
    state.rendered_map_id = map.id.clone();
    state.last_palette_sig = pal_sig;
}

type Mode7CameraQuery<'w, 's> = Query<
    'w,
    's,
    (&'static Projection, &'static Transform),
    (
        With<MainCamera>,
        Without<Mode7PlaneEntity>,
        Without<FlightCraftSprite>,
        Without<FlightShadowSprite>,
        Without<ParkedVehicleSprite>,
    ),
>;
type PlaneQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Transform, &'static mut Visibility),
    (
        With<Mode7PlaneEntity>,
        Without<MainCamera>,
        Without<FlightCraftSprite>,
        Without<FlightShadowSprite>,
        Without<ParkedVehicleSprite>,
    ),
>;
type CraftQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Transform, &'static mut Visibility),
    (
        With<FlightCraftSprite>,
        Without<MainCamera>,
        Without<Mode7PlaneEntity>,
        Without<FlightShadowSprite>,
        Without<ParkedVehicleSprite>,
    ),
>;
type ShadowQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Transform, &'static mut Visibility),
    (
        With<FlightShadowSprite>,
        Without<MainCamera>,
        Without<Mode7PlaneEntity>,
        Without<FlightCraftSprite>,
        Without<ParkedVehicleSprite>,
    ),
>;
type ParkedQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Transform, &'static mut Visibility),
    (
        With<ParkedVehicleSprite>,
        Without<MainCamera>,
        Without<Mode7PlaneEntity>,
        Without<FlightCraftSprite>,
        Without<FlightShadowSprite>,
    ),
>;

#[allow(clippy::too_many_arguments)]
fn sync_mode7_flight_scene(
    fixed_time: Res<Time<Fixed>>,
    settings: Res<SettingsState>,
    sim_res: Res<SimResource>,
    state: Res<Mode7RenderState>,
    mut materials: ResMut<Assets<Mode7Material>>,
    camera_q: Mode7CameraQuery,
    mut plane_q: PlaneQuery,
    mut craft_q: CraftQuery,
    mut shadow_q: ShadowQuery,
    mut parked_q: ParkedQuery,
) {
    let map = sim_res.sim.current_map();
    let tile_px = f32::from(map.tile_size);
    let map_w_px = f32::from(map.width) * tile_px;
    let map_h_px = f32::from(map.height) * tile_px;

    let alpha = match settings.settings.graphics.frame_pacing {
        FramePacing::Snapped60Hz => 1.0,
        FramePacing::Interpolated => fixed_time.overstep_fraction(),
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
    let aspect = logical_w / logical_h;

    if let Some((cam, cfg)) = sim_res.sim.active_mode7_camera(alpha) {
        if let Some(mat_handle) = &state.material
            && let Some(mut mat) = materials.get_mut(mat_handle)
        {
            mat.params = build_mode7_uniform(&cam, cfg, aspect, map_w_px, map_h_px);
        }

        if let Ok((mut tf, mut vis)) = plane_q.single_mut() {
            tf.translation = Vec3::new(cam_tf.translation.x, cam_tf.translation.y, MODE7_PLANE_Z);
            tf.scale = Vec3::new(logical_w, logical_h, 1.0);
            *vis = Visibility::Inherited;
        }

        let shadow_x = cam_tf.translation.x;
        let shadow_y = cam_tf.translation.y + (0.5 - MODE7_CRAFT_SCREEN_V) * logical_h;
        if let Ok((mut tf, mut vis)) = shadow_q.single_mut() {
            tf.translation = Vec3::new(shadow_x, shadow_y, FLIGHT_SHADOW_Z);
            *vis = Visibility::Inherited;
        }

        if let Ok((mut tf, mut vis)) = craft_q.single_mut() {
            let alt_frac = (cam.altitude_px / cfg.cruise_altitude_px.max(1.0)).clamp(0.0, 1.0);
            let lift_px = 4.0 + 18.0 * alt_frac;
            let turn = sim_res
                .sim
                .overworld_flight()
                .map_or(0.0, |f| f32::from(f.turn_input));
            tf.translation = Vec3::new(shadow_x, shadow_y + lift_px, FLIGHT_CRAFT_Z);
            tf.rotation = Quat::from_rotation_z(-turn * 0.18 * alt_frac);
            *vis = Visibility::Inherited;
        }

        if let Ok((_, mut vis)) = parked_q.single_mut() {
            *vis = Visibility::Hidden;
        }
        return;
    }

    if let Ok((_, mut vis)) = plane_q.single_mut() {
        *vis = Visibility::Hidden;
    }
    if let Ok((_, mut vis)) = shadow_q.single_mut() {
        *vis = Visibility::Hidden;
    }
    if let Ok((_, mut vis)) = craft_q.single_mut() {
        *vis = Visibility::Hidden;
    }

    if let Ok((mut tf, mut vis)) = parked_q.single_mut() {
        if map.mode7.is_some()
            && let Some(flight) = sim_res.sim.overworld_flight()
        {
            let (cx, cy) = flight.craft_pos_px();
            tf.translation = Vec3::new(cx, map_h_px - cy, PARKED_CRAFT_Z);
            *vis = Visibility::Inherited;
        } else {
            *vis = Visibility::Hidden;
        }
    }
}

fn sync_mode7_flight_hud(
    sim_res: Res<SimResource>,
    settings: Res<SettingsState>,
    mut panel_q: Query<&mut Visibility, With<Mode7FlightHudPanel>>,
    mut text_q: Query<(&mut Text, &mut TextFont), With<Mode7FlightHudText>>,
) {
    let Ok(mut vis) = panel_q.single_mut() else {
        return;
    };
    let Some(hud) = format_flight_hud(&sim_res.sim) else {
        *vis = Visibility::Hidden;
        return;
    };
    *vis = Visibility::Visible;
    if let Ok((mut text, mut font)) = text_q.single_mut() {
        text.0 = hud;
        font.font_size = match settings.settings.graphics.font_style {
            FontStyle::ClassicPixel => FontSize::Px(13.0),
            FontStyle::ModernHd => FontSize::Px(15.0),
        };
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use pendulum_core::{ContentStack, FLIGHT_TRANSITION_TICKS, InputFrame};

    use super::*;

    #[test]
    fn mode7_uniform_packs_camera_horizon_and_linear_sky_colors() {
        let cfg = Mode7Config::default();
        let cam = Mode7Camera::from_craft(200.0, 248.0, 1.25, 44.0, &cfg);
        let u = build_mode7_uniform(&cam, &cfg, 16.0 / 9.0, 512.0, 512.0);
        assert_eq!(u.cam_pos_yaw_alt, Vec4::new(cam.x_px, cam.y_px, 1.25, 44.0));
        assert!((u.horizon_focal_aspect_fog.x - cfg.horizon_fraction).abs() < 1e-6);
        assert!((u.horizon_focal_aspect_fog.y - cfg.focal_length).abs() < 1e-6);
        assert!((u.horizon_focal_aspect_fog.z - (16.0 / 9.0)).abs() < 1e-6);
        assert_eq!(u.map_size_wrap, Vec4::new(512.0, 512.0, 1.0, 0.0));
        assert!(u.sky_top.z > u.sky_top.x);
        assert!(u.sky_horizon.x > u.sky_top.x);
    }

    #[test]
    fn flight_hud_formats_craft_compass_altitude_and_landing_clearance() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("packs/sandbox");
        let stack = ContentStack::mount([&pack]).expect("mount sandbox");
        let db = stack.load_database().expect("load sandbox db");
        let mut sim = WorldSim::new(db).expect("boot sim");
        assert!(format_flight_hud(&sim).is_none());

        sim.enter_map("clockwork_overworld", Some("from_square"))
            .expect("enter overworld");
        assert!(format_flight_hud(&sim).is_none());

        for _ in 0..22 {
            sim.tick(InputFrame {
                move_x: 1,
                ..InputFrame::default()
            });
        }
        sim.tick(InputFrame {
            confirm_pressed: true,
            ..InputFrame::default()
        });
        for _ in 0..usize::from(FLIGHT_TRANSITION_TICKS) {
            sim.tick(InputFrame::default());
        }

        let hud_clear = format_flight_hud(&sim).expect("hud while cruising over plains");
        assert!(hud_clear.contains("Chrono Glider"), "{hud_clear}");
        assert!(hud_clear.contains("Heading: E"), "{hud_clear}");
        assert!(hud_clear.contains("Alt: 44px"), "{hud_clear}");
        assert!(hud_clear.contains("Land (Clear)"), "{hud_clear}");

        for _ in 0..24 {
            sim.tick(InputFrame {
                move_y: -1,
                ..InputFrame::default()
            });
        }
        let hud_blocked = format_flight_hud(&sim).expect("hud over sea");
        assert!(hud_blocked.contains("Land (Blocked)"), "{hud_blocked}");
    }
}
